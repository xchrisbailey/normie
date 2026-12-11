//! `Thread` triage actions (done, trash, star, read, mute, label, snooze) and the `Undo` stack.

use super::*;

/// Maximum number of triage actions kept on the in-memory `Undo` (`z`) stack.
const MAX_UNDO_STACK: usize = 50;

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
    /// Adds the selected `Thread`'s sender to the VIP list, or takes them off, and says so.
    pub fn set_selected_sender_vip(&mut self, on: bool) -> bool {
        let Some(sender) = self.selected_row().and_then(|r| r.tags.sender.clone()) else {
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
        mut tx: Option<&mut Tx>,
    ) -> bool {
        let Some(row) = self.selected_row().cloned() else {
            return false;
        };

        if let Some(tx_ref) = tx.as_deref_mut() {
            tx_ref.instant();
        }

        let is_snooze = matches!(action, ThreadAction::Snooze { .. });
        let updated = optimistic(&row);
        let was_removed = updated.is_none();
        match updated {
            Some(next_row) => {
                if let Some(slot) = self.all_rows.iter_mut().find(|r| r.key == row.key) {
                    *slot = next_row;
                }
                self.recompute_visible_rows();
            }
            None => {
                self.all_rows.retain(|r| r.key != row.key);
                self.rows.retain(|r| r.key != row.key);
                if self.rows.is_empty() {
                    self.selected = 0;
                } else if self.selected >= self.rows.len() {
                    self.selected = self.rows.len() - 1;
                }
                self.sync_tray();
            }
        }
        let left_view = was_removed || !self.rows.iter().any(|r| r.key == row.key);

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
        self.version = self.version.wrapping_add(1);

        if left_view {
            if self.reader.is_some() {
                if self.rows.is_empty() {
                    self.close_reader(tx);
                } else {
                    self.open_selected_thread(tx);
                }
                return true;
            }
            self.prefetcher
                .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);
            if let Some(tx) = tx
                && let Some(next_row) = self.selected_row()
            {
                tx.scroll_into_view_in(
                    "inbox-scroll",
                    format!("row-{}-{}", next_row.account_id, next_row.thread_key),
                );
            }
        } else if self.reader.is_some() {
            self.restore_reader_focus_if_needed(tx);
        }
        true
    }

    /// Marks the currently selected `Thread` as `Done` in SQLite and queues server replay.
    pub fn mark_selected_done(&mut self, tx: Option<&mut Tx>) -> bool {
        self.triage_selected(ThreadAction::Done, |_| None, None, tx)
    }

    /// Toggles Star (`\Flagged`) on the currently selected `Thread` optimistically.
    pub fn toggle_selected_star(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.selected_row() else {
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

    /// Toggles Read / Unread (`\Seen`) on the currently selected `Thread` optimistically.
    pub fn toggle_selected_read(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.selected_row() else {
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

    /// Moves the currently selected `Thread` to Trash (`#`) after the undo hold window.
    pub fn delete_selected(&mut self, tx: Option<&mut Tx>) -> bool {
        self.triage_selected(ThreadAction::Delete, |_| None, None, tx)
    }

    /// Mutes the selected `Thread` (or unmutes it if already muted).
    pub fn toggle_selected_mute(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.selected_row() else {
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

    /// Applies or removes a `Label` on the currently selected `Thread` optimistically and queues server replay.
    pub fn apply_label_to_selected(&mut self, label: &str, on: bool, tx: Option<&mut Tx>) -> bool {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Some(row) = self.selected_row() else {
            return false;
        };
        let moves = self
            .store
            .labels(&row.account_id)
            .map(|ls| ls.moves)
            .unwrap_or(false);
        if moves && !on {
            return false;
        }
        let label_owned = trimmed.to_string();
        self.triage_selected(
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
        )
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
        self.palette.open = false;
        self.palette.query.clear();
        self.palette.selected = 0;
        self.key_help_open = false;
        self.search.reset(false);
        self.when_picker.open_mode(
            WhenPickerMode::Snooze { thread_key },
            normie_core::current_epoch_ms(),
        );
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Snoozes `key` until `until_ms`, moving it locally and remotely into `Snoozed`.
    pub fn snooze_thread(&mut self, key: &str, until_ms: i64, mut tx: Option<&mut Tx>) -> bool {
        if self.selected_row().is_some_and(|r| r.key == key) {
            return self.triage_selected(
                ThreadAction::Snooze { until: until_ms },
                |r| {
                    let mut next = r.clone();
                    next.tags.snoozed_until = Some(until_ms);
                    Some(next)
                },
                None,
                tx,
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
        if let Some(tx_ref) = tx.as_deref_mut() {
            tx_ref.instant();
        }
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
        if let Some(tx_ref) = tx.as_deref_mut() {
            tx_ref.instant();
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

        self.prefetcher.invalidate(&entry.key);
        let _ = self.refresh_inbox();
        self.pending_status = self.store.pending_status().unwrap_or_default();

        if let Some(tx_ref) = tx.as_deref_mut() {
            tx_ref.instant();
        }
        if let Some(idx) = self.rows.iter().position(|r| r.key == entry.key) {
            self.selected = idx;
            if self.reader.is_some() {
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
