//! `Thread` triage actions (done, trash, star, read, mute, label, snooze) and the `Undo` stack.

use super::*;
use rune::{Haptic, HapticOutcome, ImpactStrength, Live};

/// Maximum number of triage actions kept on the in-memory `Undo` (`z`) stack.
const MAX_UNDO_STACK: usize = 50;

/// Combined width (logical pt) of the revealed left-swipe action tray (`Snooze` + `More`).
pub const SWIPE_LEFT_TRAY_W: f32 = 152.0;

/// Horizontal drag distance (logical pt) required to snap open the left-swipe tray (`Snooze` + `More`).
pub const SWIPE_REVEAL_THRESHOLD: f32 = 44.0;

/// Horizontal drag distance (logical pt) required to commit right-swipe `Done`.
pub const SWIPE_DONE_THRESHOLD: f32 = 112.0;

/// Horizontal drag distance (logical pt) required to directly open `Snooze` on full left swipe.
pub const SWIPE_SNOOZE_FULL_THRESHOLD: f32 = 216.0;

/// Interactive row-swipe state for the mobile `Unified Inbox` / `Splits` list.
#[derive(Clone, Debug)]
pub struct RowSwipeState {
    pub active_key: Option<String>,
    pub dx: f32,
    pub revealed_left: bool,
    pub threshold_crossed: bool,
    pub full_threshold_crossed: bool,
    pub more_menu_key: Option<String>,
    pub offset: Live<[f32; 2]>,
}

impl Default for RowSwipeState {
    fn default() -> Self {
        Self {
            active_key: None,
            dx: 0.0,
            revealed_left: false,
            threshold_crossed: false,
            full_threshold_crossed: false,
            more_menu_key: None,
            offset: Live::new([0.0, 0.0]),
        }
    }
}

impl RowSwipeState {
    /// Returns `true` when `key` is the currently swiping or snapped-open row.
    pub fn is_active_for(&self, key: &str) -> bool {
        self.active_key.as_deref() == Some(key)
    }

    /// Returns `true` when `key` is snapped open showing `Snooze` and `More`.
    pub fn is_revealed_for(&self, key: &str) -> bool {
        self.revealed_left && self.is_active_for(key)
    }

    /// Returns the resting X offset for `key` at the start of a new drag.
    pub fn resting_dx(&self, key: &str) -> f32 {
        if self.is_revealed_for(key) {
            -SWIPE_LEFT_TRAY_W
        } else {
            0.0
        }
    }

    /// Resets any active or snapped-open row swipe back to `[0.0, 0.0]`.
    pub fn reset(&mut self) -> bool {
        let had_active = self.active_key.is_some() || self.revealed_left || self.dx != 0.0;
        self.active_key = None;
        self.dx = 0.0;
        self.revealed_left = false;
        self.threshold_crossed = false;
        self.full_threshold_crossed = false;
        self.offset.set([0.0, 0.0]);
        had_active
    }
}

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

/// Callback invoked when the user asks to check every `Account` for new mail right now.
/// Returns the ids of the `Account`s whose sync was asked to run.
pub type SyncRequester = Arc<dyn Fn() -> Vec<AccountId> + Send + Sync>;

impl NormieApp {
    /// Adds the active or selected `Thread`'s sender to the VIP list, or takes them off, and says so.
    pub fn set_selected_sender_vip(&mut self, on: bool) -> bool {
        let Some(sender) = self.active_thread_row().and_then(|r| r.tags.sender) else {
            return false;
        };
        if let Err(err) = self.store.set_vip(&sender, on) {
            self.push_toast(
                ToastKind::Error,
                format!("Couldn't update the VIP list: {err}"),
            );
            return false;
        }
        // VIP changes which Splits a sender's Threads fall into.
        let _ = self.refresh_inbox();
        self.push_toast(
            ToastKind::Note,
            if on {
                format!("{sender} is a VIP")
            } else {
                format!("{sender} is no longer a VIP")
            },
        );
        true
    }

    pub(super) fn triage_selected(
        &mut self,
        action: ThreadAction,
        optimistic: impl FnOnce(&ThreadRow) -> Option<ThreadRow>,
        undo_after: Option<ThreadAction>,
        tx: Option<&mut Tx>,
    ) -> bool {
        let Some(key) = self
            .reader
            .as_ref()
            .map(|r| r.key.clone())
            .or_else(|| self.selected_row().map(|r| r.key.clone()))
        else {
            return false;
        };
        self.triage_key(&key, action, optimistic, undo_after, tx, true)
    }

    pub(super) fn triage_key(
        &mut self,
        key: &str,
        action: ThreadAction,
        optimistic: impl FnOnce(&ThreadRow) -> Option<ThreadRow>,
        undo_after: Option<ThreadAction>,
        tx: Option<&mut Tx>,
        scroll_selected: bool,
    ) -> bool {
        let row_idx_opt = self.rows.iter().position(|r| r.key == key);
        let Some(row) = (match row_idx_opt {
            Some(idx) => Some(self.rows[idx].clone()),
            None => self.thread_row_by_key(key, None),
        }) else {
            return false;
        };
        let was_selected = row_idx_opt.is_some_and(|idx| idx == self.selected);

        let is_snooze = matches!(action, ThreadAction::Snooze { .. });
        let updated = optimistic(&row);
        let was_removed = updated.is_none();
        match updated {
            Some(next_row) => {
                if let Some(slot) = self.all_rows.iter_mut().find(|r| r.key == row.key) {
                    *slot = next_row;
                }
                if row_idx_opt.is_some() {
                    self.recompute_visible_rows();
                } else {
                    #[cfg(target_os = "macos")]
                    self.sync_tray();
                    self.sync_badge();
                }
            }
            None => {
                self.all_rows.retain(|r| r.key != row.key);
                if let Some(row_idx) = row_idx_opt {
                    self.rows.retain(|r| r.key != row.key);
                    if self.rows.is_empty() {
                        self.selected = 0;
                    } else if row_idx < self.selected {
                        self.selected = self.selected.saturating_sub(1);
                    } else if self.selected >= self.rows.len() {
                        self.selected = self.rows.len() - 1;
                    }
                }
                #[cfg(target_os = "macos")]
                self.sync_tray();
                self.sync_badge();
            }
        }
        let left_view =
            was_removed || (row_idx_opt.is_some() && !self.rows.iter().any(|r| r.key == row.key));
        self.row_swipe.reset();

        let change_ids = match self.store.record_action(
            &row.key,
            &action,
            normie_core::current_epoch_ms(),
            DELETE_HOLD_MS,
        ) {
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
        let _ = self.reconcile_scheduled_notifications();
        self.version = self.version.wrapping_add(1);

        let reader_matches = self.reader.as_ref().is_some_and(|r| r.key == row.key);
        if left_view {
            if reader_matches {
                if row_idx_opt.is_none() || self.rows.is_empty() {
                    self.close_reader(tx);
                } else {
                    self.open_selected_thread(tx);
                }
                return true;
            }
            if row_idx_opt.is_some() {
                self.prefetcher
                    .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);
                if scroll_selected
                    && was_selected
                    && let Some(tx) = tx
                    && let Some(next_row) = self.selected_row()
                {
                    tx.scroll_into_view_in(
                        "inbox-scroll",
                        format!("row-{}-{}", next_row.account_id, next_row.thread_key),
                    );
                }
            }
        } else if self.reader.is_some() {
            self.restore_reader_focus_if_needed(tx);
        }
        true
    }

    /// Resets any active or snapped-open row swipe back to resting `[0.0, 0.0]`.
    pub fn reset_row_swipe(&mut self) {
        if self.row_swipe.reset() {
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Updates live row-swipe translation and emits threshold-crossing haptics.
    pub fn begin_or_update_row_swipe(&mut self, key: &str, raw_dx: f32, row_w: f32, tx: &mut Tx) {
        let max_travel = row_w.max(260.0);
        let dx = raw_dx.clamp(-max_travel, max_travel);
        let same_row = self.row_swipe.is_active_for(key);
        let prev_dir_right = self.row_swipe.dx >= 0.0;
        let next_dir_right = dx >= 0.0;
        let needs_rebuild = !same_row || prev_dir_right != next_dir_right;

        if !same_row {
            self.row_swipe.reset();
            self.row_swipe.active_key = Some(key.to_string());
        } else if prev_dir_right != next_dir_right {
            self.row_swipe.threshold_crossed = false;
            self.row_swipe.full_threshold_crossed = false;
        }
        self.row_swipe.revealed_left = false;
        self.row_swipe.dx = dx;
        self.row_swipe.offset.set([dx, 0.0]);

        if next_dir_right {
            let crossed = dx >= SWIPE_DONE_THRESHOLD;
            if crossed && !self.row_swipe.threshold_crossed {
                tx.haptic(Haptic::Impact(ImpactStrength::Light));
            }
            self.row_swipe.threshold_crossed = crossed;
        } else {
            let crossed_reveal = dx <= -SWIPE_REVEAL_THRESHOLD;
            if crossed_reveal && !self.row_swipe.threshold_crossed {
                tx.haptic(Haptic::Impact(ImpactStrength::Light));
            }
            self.row_swipe.threshold_crossed = crossed_reveal;

            let crossed_full = dx <= -SWIPE_SNOOZE_FULL_THRESHOLD;
            if crossed_full && !self.row_swipe.full_threshold_crossed {
                tx.haptic(Haptic::Impact(ImpactStrength::Medium));
            }
            self.row_swipe.full_threshold_crossed = crossed_full;
        }

        if needs_rebuild {
            self.version = self.version.wrapping_add(1);
        } else {
            tx.live_only();
        }
    }

    /// Finalizes a row-swipe gesture on pointer release (`Phase::Up`).
    pub fn finish_row_swipe(
        &mut self,
        key: &str,
        raw_dx: f32,
        row_w: f32,
        cancelled: bool,
        tx: &mut Tx,
    ) {
        if cancelled {
            self.reset_row_swipe();
            return;
        }
        let max_travel = row_w.max(260.0);
        let dx = raw_dx.clamp(-max_travel, max_travel);
        if dx >= SWIPE_DONE_THRESHOLD {
            self.row_swipe.reset();
            if self.mark_thread_done_by_key(key, Some(tx)) {
                tx.haptic(Haptic::Notify(HapticOutcome::Success));
                self.push_undo_toast("Marked Done");
            } else {
                self.version = self.version.wrapping_add(1);
            }
        } else if dx <= -SWIPE_SNOOZE_FULL_THRESHOLD {
            self.row_swipe.reset();
            if self.open_snooze_picker_for_key(key, Some(tx)) {
                tx.haptic(Haptic::Impact(ImpactStrength::Medium));
            } else {
                self.version = self.version.wrapping_add(1);
            }
        } else if dx <= -SWIPE_REVEAL_THRESHOLD {
            self.row_swipe.active_key = Some(key.to_string());
            self.row_swipe.dx = -SWIPE_LEFT_TRAY_W;
            self.row_swipe.revealed_left = true;
            self.row_swipe.threshold_crossed = true;
            self.row_swipe.full_threshold_crossed = false;
            self.row_swipe.offset.set([-SWIPE_LEFT_TRAY_W, 0.0]);
            self.version = self.version.wrapping_add(1);
        } else {
            self.reset_row_swipe();
        }
    }

    /// Marks `Thread` `key` as `Done` optimistically in SQLite + UI and queues server replay.
    pub fn mark_thread_done_by_key(&mut self, key: &str, tx: Option<&mut Tx>) -> bool {
        self.triage_key(key, ThreadAction::Done, |_| None, None, tx, false)
    }

    /// Moves `Thread` `key` to Trash optimistically and queues held server replay.
    pub fn delete_thread_by_key(&mut self, key: &str, tx: Option<&mut Tx>) -> bool {
        self.triage_key(key, ThreadAction::Delete, |_| None, None, tx, false)
    }

    /// Toggles Read / Unread (`\Seen`) on `Thread` `key` optimistically and queues server replay.
    pub fn toggle_thread_read_by_key(&mut self, key: &str, tx: Option<&mut Tx>) -> bool {
        let Some(unread) = self.rows.iter().find(|r| r.key == key).map(|r| r.unread) else {
            return false;
        };
        self.triage_key(
            key,
            ThreadAction::Read { on: unread },
            |r| {
                let mut next = r.clone();
                next.unread = !unread;
                Some(next)
            },
            None,
            tx,
            false,
        )
    }

    /// Opens `WhenPicker` in `Snooze` mode for `Thread` `key`.
    pub fn open_snooze_picker_for_key(&mut self, key: &str, _tx: Option<&mut Tx>) -> bool {
        if !self.rows.iter().any(|r| r.key == key) {
            return false;
        }
        self.reader_host.resign_focus();
        self.dismiss_overlays();
        self.when_picker.open_mode(
            WhenPickerMode::Snooze {
                thread_key: key.to_string(),
            },
            normie_core::current_epoch_ms(),
        );
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Selects `Thread` `key` and opens the shared `LabelPicker` overlay for it.
    pub fn open_label_picker_for_key(&mut self, key: &str, tx: Option<&mut Tx>) -> bool {
        let Some(idx) = self.rows.iter().position(|r| r.key == key) else {
            return false;
        };
        self.row_swipe.reset();
        self.row_swipe.more_menu_key = None;
        self.selected = idx;
        self.open_label_picker(tx)
    }

    /// Opens the mobile swipe `More` action sheet for `Thread` `key`.
    pub fn open_swipe_more_menu(&mut self, key: &str) -> bool {
        if !self.rows.iter().any(|r| r.key == key) {
            return false;
        }
        self.row_swipe.reset();
        self.row_swipe.more_menu_key = Some(key.to_string());
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Dismisses the mobile swipe `More` action sheet if open.
    pub fn close_swipe_more_menu(&mut self) {
        if self.row_swipe.more_menu_key.take().is_some() {
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Undoes the triage action associated with an Undo toast and dismisses that toast.
    pub fn undo_toast(&mut self, toast_id: u64, mut tx: Option<&mut Tx>) -> bool {
        let undone = self.undo_last(tx.as_deref_mut());
        self.dismiss_toast(toast_id);
        if undone && let Some(tx_ref) = tx {
            tx_ref.haptic(Haptic::Notify(HapticOutcome::Success));
        }
        undone
    }

    /// Marks the currently selected `Thread` as `Done` in SQLite and queues server replay.
    pub fn mark_selected_done(&mut self, tx: Option<&mut Tx>) -> bool {
        self.triage_selected(ThreadAction::Done, |_| None, None, tx)
    }

    /// Toggles Star (`\Flagged`) on the active Reader or selected `Thread` optimistically.
    pub fn toggle_selected_star(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.active_thread_row() else {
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

    /// Toggles Read / Unread (`\Seen`) on the active Reader or selected `Thread` optimistically.
    pub fn toggle_selected_read(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.active_thread_row() else {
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

    /// Moves the active Reader or selected `Thread` to Trash (`#`) after the undo hold window.
    pub fn delete_selected(&mut self, tx: Option<&mut Tx>) -> bool {
        self.triage_selected(ThreadAction::Delete, |_| None, None, tx)
    }

    /// Mutes the active Reader or selected `Thread` (or unmutes it if already muted).
    pub fn toggle_selected_mute(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.active_thread_row() else {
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

    /// Applies or removes a `Label` on the active Reader or selected `Thread` optimistically and queues server replay.
    pub fn apply_label_to_selected(&mut self, label: &str, on: bool, tx: Option<&mut Tx>) -> bool {
        let target_key = self
            .reader
            .as_ref()
            .map(|r| r.key.clone())
            .or_else(|| self.selected_row().map(|r| r.key.clone()));
        let Some(key) = target_key else {
            return false;
        };
        self.apply_label_to_key(&key, label, on, tx)
    }

    /// Applies or removes a `Label` on `Thread` `key` optimistically and queues server replay.
    pub fn apply_label_to_key(
        &mut self,
        key: &str,
        label: &str,
        on: bool,
        mut tx: Option<&mut Tx>,
    ) -> bool {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some((account_id, thread_key)) = parse_thread_key(key) else {
            return false;
        };
        let moves = self
            .store
            .labels(&account_id)
            .map(|ls| ls.moves)
            .unwrap_or(false);
        if moves && !on {
            return false;
        }
        let label_owned = trimmed.to_string();
        if self.rows.iter().any(|r| r.key == key) {
            let is_selected = self.selected_row().is_some_and(|r| r.key == key);
            return self.triage_key(
                key,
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
                is_selected,
            );
        }

        let Ok(Some(prev)) = self.store.thread_row(&account_id, &thread_key) else {
            return false;
        };
        let action = ThreadAction::Label {
            label: label_owned,
            on,
        };
        let Ok(res) = self.store.record_action(
            key,
            &action,
            normie_core::current_epoch_ms(),
            DELETE_HOLD_MS,
        ) else {
            return false;
        };
        let change_ids: Vec<i64> = res.changes.into_iter().map(|c| c.id).collect();
        self.pending_status = self.store.pending_status().unwrap_or_default();
        self.undo_stack.push(UndoEntry {
            key: key.to_string(),
            prev,
            change_ids,
            undo_after: None,
        });
        if self.undo_stack.len() > MAX_UNDO_STACK {
            let overflow = self.undo_stack.len() - MAX_UNDO_STACK;
            self.undo_stack.drain(..overflow);
        }
        self.prefetcher.invalidate(key);
        if let Some(req) = &self.replay_requester {
            req(&account_id);
        }
        let _ = self.refresh_inbox();
        self.version = self.version.wrapping_add(1);
        if self.reader.as_ref().is_some_and(|r| r.key == key) {
            if moves {
                if self.rows.is_empty() {
                    self.close_reader(tx.as_deref_mut());
                } else {
                    self.open_selected_thread(tx);
                }
            } else {
                self.restore_reader_focus_if_needed(tx);
            }
        }
        true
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
        self.dismiss_overlays();
        self.when_picker.open_mode(
            WhenPickerMode::Snooze { thread_key },
            normie_core::current_epoch_ms(),
        );
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Opens the shared `WhenPicker` modal in `ThreadReminder` mode for the active or selected sent `Thread`.
    pub fn open_thread_reminder_picker(&mut self, _tx: Option<&mut Tx>) -> bool {
        let target = self
            .reader
            .as_ref()
            .map(|r| (r.account_id.clone(), r.thread_key.clone()))
            .or_else(|| {
                self.selected_row()
                    .map(|r| (r.account_id.clone(), r.thread_key.clone()))
            });
        let Some((account_id, thread_key)) = target else {
            return false;
        };
        let Some(message_id) = self
            .store
            .latest_sent_message_id(&account_id, &thread_key)
            .ok()
            .flatten()
        else {
            self.push_toast(
                ToastKind::Note,
                "Reminders can only be set on a sent Thread waiting for a reply.",
            );
            return false;
        };
        self.reader_host.resign_focus();
        self.dismiss_overlays();
        self.when_picker.open_mode(
            WhenPickerMode::ThreadReminder {
                account_id,
                thread_key,
                message_id,
            },
            normie_core::current_epoch_ms(),
        );
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Persists a `Reminder` due timestamp for an already-sent `Thread` and wakes the scheduler.
    pub fn set_thread_reminder(
        &mut self,
        account_id: &str,
        thread_key: &str,
        message_id: &str,
        due_at_ms: i64,
        tx: Option<&mut Tx>,
    ) -> bool {
        if self
            .store
            .upsert_reminder(account_id, message_id, due_at_ms)
            .is_err()
        {
            self.push_toast(ToastKind::Error, "Couldn't save Reminder.");
            self.restore_reader_focus_if_needed(tx);
            return false;
        }
        if let Some(ref notifier) = self.outbox_notifier {
            notifier.notify_one();
        }
        let _ = self.reconcile_scheduled_notifications();
        let now_ms = normie_core::current_epoch_ms();
        let when_label = normie_core::when::describe_when_ms(due_at_ms, now_ms, true);
        let note = format!("Reminder set for {when_label} if nobody replies");
        if let Some(open) = self.reader.as_mut()
            && open.account_id == account_id
            && open.thread_key == thread_key
        {
            open.reminder_due_at = Some(due_at_ms);
            open.status_note = Some(note);
        } else {
            self.push_toast(ToastKind::Note, note);
        }
        self.version = self.version.wrapping_add(1);
        self.restore_reader_focus_if_needed(tx);
        true
    }

    /// Refreshes the `Unified Inbox` and clears any stale open-Reader reminder state when a
    /// scheduled `Reminder` fires in the background [`Scheduler`].
    pub fn on_reminder_fired(&mut self, account_id: &str, thread_key: &str) {
        let _ = self.refresh_inbox();
        self.pending_status = self.store.pending_status().unwrap_or_default();
        if let Some(open) = self.reader.as_mut()
            && open.account_id == account_id
            && open.thread_key == thread_key
        {
            open.reminder_due_at = None;
            open.status_note = Some("Reminder due — returned to Unified Inbox".to_string());
        }
        self.version = self.version.wrapping_add(1);
    }

    /// Snoozes `key` until `until_ms`, moving it locally and remotely into `Snoozed`.
    pub fn snooze_thread(&mut self, key: &str, until_ms: i64, mut tx: Option<&mut Tx>) -> bool {
        if self.rows.iter().any(|r| r.key == key) {
            let is_selected = self.selected_row().is_some_and(|r| r.key == key);
            return self.triage_key(
                key,
                ThreadAction::Snooze { until: until_ms },
                |r| {
                    let mut next = r.clone();
                    next.tags.snoozed_until = Some(until_ms);
                    Some(next)
                },
                None,
                tx,
                is_selected,
            );
        }
        let Ok(res) = self.store.record_action(
            key,
            &ThreadAction::Snooze { until: until_ms },
            normie_core::current_epoch_ms(),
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
                .wake_snooze(&account_id, &thread_key, normie_core::current_epoch_ms())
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
            let _ = self.store.record_action(
                &entry.key,
                &after,
                normie_core::current_epoch_ms(),
                DELETE_HOLD_MS,
            );
        }

        self.row_swipe.reset();
        self.toasts.retain(|t| !t.can_undo);
        self.prefetcher.invalidate(&entry.key);
        let _ = self.refresh_inbox();
        self.pending_status = self.store.pending_status().unwrap_or_default();

        if let Some(idx) = self.rows.iter().position(|r| r.key == entry.key) {
            self.selected = idx;
            if self.reader.as_ref().is_some_and(|r| r.key != entry.key) {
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
}
