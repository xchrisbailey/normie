//! Optimistic triage: planning local edits, the replay queue, undo, and rollback.

use crate::domain::{
    AccountId, ChangeResult, FLAGGED_FLAG, INBOX_LABEL, MessageEdit, PendingChange, PendingStatus,
    SEEN_FLAG, SNOOZED_LABEL, TRASH_LABEL, ThreadAction, parse_thread_key,
};
use crate::store::actor::{RecordActionResult, RollbackResult, Store, StoreError, UndoResult};
use crate::store::queries::{is_user_label_folder, my_addresses};
use crate::store::schedule::drop_snoozes_for_tx;
use crate::store::sync::refresh_thread;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Number of applied/undone rows retained for `Undo` (`z`) history.
const KEEP_APPLIED: i64 = 500;

impl Store {
    /// Marks a `Thread` as [`Done`](crate::domain::ThreadAction::Done) locally (`in_inbox = 0`).
    /// Returns `true` if a row was updated out of the inbox.
    pub fn mark_done(&self, account_id: &str, thread_key: &str) -> Result<bool, StoreError> {
        let account_id = account_id.to_string();
        let thread_key = thread_key.to_string();
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            let changed = tx.execute(
                "UPDATE threads SET in_inbox = 0, reminded_at = NULL
                 WHERE account_id = ?1 AND thread_key = ?2 AND (in_inbox = 1 OR reminded_at IS NOT NULL)",
                params![account_id, thread_key],
            )?;
            tx.execute(
                "UPDATE messages SET in_inbox = 0
                 WHERE account_id = ?1 AND thread_key = ?2 AND in_inbox = 1",
                params![account_id, thread_key],
            )?;
            tx.commit()?;
            Ok(changed > 0)
        })
    }

    /// Records a triage action on a `Thread` (`accountId:threadKey`), mutating SQLite
    /// optimistically and queueing server replay edits in `pending_changes`.
    pub fn record_action(
        &self,
        key: &str,
        action: &ThreadAction,
        now_ms: i64,
        hold_ms: i64,
    ) -> Result<RecordActionResult, StoreError> {
        let key = key.to_string();
        let action = action.clone();
        self.with_writer(move |conn| {
            let mine = my_addresses(conn)?;
            let tx = conn.transaction()?;
            let res = record_action_tx(&tx, &key, &action, now_ms, hold_ms, &mine)?;
            tx.commit()?;
            Ok(res)
        })
    }

    /// Lists queued `pending_changes` ready to replay for `account_id` at `now_ms`.
    ///
    /// Clears `cancelled` rows and holds back any `Thread` with a held edit (`send_after > now_ms`).
    pub fn pending_changes(
        &self,
        account_id: &str,
        now_ms: i64,
    ) -> Result<Vec<PendingChange>, StoreError> {
        let account_id = account_id.to_string();
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM pending_changes WHERE account_id = ?1 AND state = 'cancelled'",
                params![account_id],
            )?;
            let rows = list_pending_rows(&tx, &account_id)?;
            tx.commit()?;
            let mut held: HashSet<String> = HashSet::new();
            let mut out = Vec::new();
            for row in rows {
                if row.send_after > now_ms || held.contains(&row.change.thread_key) {
                    held.insert(row.change.thread_key);
                } else {
                    out.push(row.change);
                }
            }
            Ok(out)
        })
    }

    /// Returns the earliest `send_after` timestamp (ms) for a held pending change of `account_id`.
    pub fn next_send_at(&self, account_id: &str) -> Result<Option<i64>, StoreError> {
        let account_id = account_id.to_string();
        self.with_reader(move |conn| {
            conn.query_row(
                "SELECT min(send_after) FROM pending_changes
                 WHERE account_id = ?1 AND state = 'pending' AND send_after > 0",
                params![account_id],
                |r| r.get(0),
            )
        })
    }

    /// Returns total pending operations and those waiting after at least one server error.
    pub fn pending_status(&self) -> Result<PendingStatus, StoreError> {
        self.with_reader(|conn| {
            let (p_count, p_wait): (i64, i64) = conn.query_row(
                "SELECT count(*), count(last_error) FROM pending_changes WHERE state = 'pending'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let (o_count, o_wait): (i64, i64) = conn.query_row(
                "SELECT count(*), count(last_error) FROM outbox WHERE state IN ('queued', 'sending')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(PendingStatus {
                count: (p_count + o_count).max(0) as usize,
                waiting: (p_wait + o_wait).max(0) as usize,
            })
        })
    }

    /// Marks pending change `id` as applied on the server, returning `Some(account_id)` if the
    /// change was cancelled while in flight and its inverse was queued for replay.
    pub fn change_applied(
        &self,
        id: i64,
        result: Option<&ChangeResult>,
    ) -> Result<Option<AccountId>, StoreError> {
        let result = result.cloned();
        self.with_writer(move |conn| {
            let Some(c) = load_change_row(conn, id)? else {
                return Ok(None);
            };
            let result_json = result.as_ref().and_then(|r| serde_json::to_string(r).ok());
            if c.state == "cancelled" {
                let inverse = inverse_change(&c, result_json.as_deref());
                let tx = conn.transaction()?;
                if let Some(inv) = &inverse {
                    queue_change_tx(
                        &tx,
                        &c.account_id,
                        &c.thread_key,
                        &inv.mailbox,
                        &inv.uids,
                        &inv.edit,
                        c.created_at,
                        0,
                    )?;
                }
                tx.execute("DELETE FROM pending_changes WHERE id = ?1", params![id])?;
                tx.commit()?;
                return Ok(inverse.map(|_| c.account_id));
            }
            let tx = conn.transaction()?;
            let edit: MessageEdit = serde_json::from_str(&c.edit_json).unwrap_or_default();
            if let (Some(dest), Some(res)) = (edit.move_to.as_deref(), result.as_ref())
                && let Some(moved_uids) = res.moved_uids.as_deref()
            {
                let orig_uids: Vec<u32> = serde_json::from_str(&c.uids_json).unwrap_or_default();
                relocate_moved_messages(
                    &tx,
                    &c.account_id,
                    &c.thread_key,
                    &c.mailbox,
                    &orig_uids,
                    dest,
                    moved_uids,
                )?;
            }
            tx.execute(
                "UPDATE pending_changes SET state = 'applied', last_error = NULL, result_json = ?1 WHERE id = ?2",
                params![result_json, id],
            )?;
            tx.execute(
                "DELETE FROM pending_changes
                 WHERE state IN ('applied', 'undone')
                   AND id <= (SELECT coalesce(max(id), 0) FROM pending_changes) - ?1",
                params![KEEP_APPLIED],
            )?;
            tx.commit()?;
            Ok(None)
        })
    }

    /// Records a failed replay attempt on `id`, incrementing `attempts` only for server rejections.
    pub fn change_failed(&self, id: i64, error: &str, rejected: bool) -> Result<i64, StoreError> {
        let error = error.to_string();
        self.with_writer(move |conn| {
            let Some(c) = load_change_row(conn, id)? else {
                return Ok(0);
            };
            if c.state == "cancelled" {
                conn.execute("DELETE FROM pending_changes WHERE id = ?1", params![id])?;
                return Ok(0);
            }
            conn.execute(
                "UPDATE pending_changes SET attempts = attempts + ?1, last_error = ?2 WHERE id = ?3",
                params![i64::from(rejected), error, id],
            )?;
            let attempts: i64 = conn
                .query_row(
                    "SELECT attempts FROM pending_changes WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            Ok(attempts)
        })
    }

    /// Gives up on permanently rejected pending change `id`, deleting it and reverting SQLite locally.
    pub fn rollback_change(&self, id: i64) -> Result<Option<RollbackResult>, StoreError> {
        self.with_writer(move |conn| {
            let Some(c) = load_change_row(conn, id)? else {
                return Ok(None);
            };
            if c.state != "pending" {
                return Ok(None);
            }
            let mine = my_addresses(conn)?;
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM pending_changes WHERE id = ?1", params![id])?;
            let inbox_changed = revert_locally_tx(&tx, &c, &mine)?;
            tx.commit()?;
            let subject: String = conn
                .query_row(
                    "SELECT subject FROM threads WHERE account_id = ?1 AND thread_key = ?2",
                    params![c.account_id, c.thread_key],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_default();
            Ok(Some(RollbackResult {
                account_id: c.account_id,
                thread_key: c.thread_key,
                subject,
                inbox_changed,
            }))
        })
    }

    /// Undoes triage changes (`ids`, newest first) locally and cancels/reverses server replay.
    pub fn undo_changes(&self, ids: &[i64]) -> Result<UndoResult, StoreError> {
        let ids = ids.to_vec();
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            drop_snoozes_for_tx(&tx, &ids)?;
            let res = undo_changes_tx(&tx, &ids)?;
            tx.commit()?;
            Ok(res)
        })
    }
}

struct ActionMessage {
    mailbox: String,
    uid: u32,
    labels: Vec<String>,
    unread: bool,
    starred: bool,
    role: Option<String>,
}

struct Folders {
    archive: String,
    trash: String,
    snoozed: String,
}

pub(super) struct PendingRow {
    pub(super) change: PendingChange,
    pub(super) send_after: i64,
}

struct StoredChangeRow {
    id: i64,
    account_id: String,
    thread_key: String,
    mailbox: String,
    uids_json: String,
    edit_json: String,
    result_json: Option<String>,
    state: String,
    created_at: i64,
}

struct InverseSpec {
    mailbox: String,
    uids: Vec<u32>,
    edit: MessageEdit,
}

fn edited_list(xs: &[String], add: Option<&[String]>, remove: Option<&[String]>) -> Vec<String> {
    let remove_set: HashSet<&str> = remove.unwrap_or(&[]).iter().map(String::as_str).collect();
    let mut out: Vec<String> = Vec::with_capacity(xs.len());
    let mut seen: HashSet<String> = HashSet::new();
    for item in xs {
        if !remove_set.contains(item.as_str()) && seen.insert(item.clone()) {
            out.push(item.clone());
        }
    }
    if let Some(to_add) = add {
        for item in to_add {
            if seen.insert(item.clone()) {
                out.push(item.clone());
            }
        }
    }
    out
}

fn folders_of(conn: &Connection, account_id: &str) -> rusqlite::Result<Option<Folders>> {
    let mut stmt = conn.prepare_cached("SELECT path, role FROM mailboxes WHERE account_id = ?1")?;
    let boxes: Vec<(String, Option<String>)> = stmt
        .query_map(params![account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if boxes.is_empty() || boxes.iter().any(|(_, r)| r.as_deref() == Some("all")) {
        return Ok(None);
    }
    let archive = boxes
        .iter()
        .find(|(_, r)| r.as_deref() == Some("archive"))
        .map(|(p, _)| p.clone())
        .unwrap_or_else(|| "Archive".to_string());
    let trash = boxes
        .iter()
        .find(|(_, r)| r.as_deref() == Some("trash"))
        .map(|(p, _)| p.clone())
        .unwrap_or_else(|| "Trash".to_string());
    Ok(Some(Folders {
        archive,
        trash,
        snoozed: SNOOZED_LABEL.to_string(),
    }))
}

fn plan_folder_action<'a>(
    action: &ThreadAction,
    msgs: &'a [ActionMessage],
    folders: &Folders,
) -> Option<Vec<(Vec<&'a ActionMessage>, MessageEdit)>> {
    let in_inbox = || -> Vec<&'a ActionMessage> {
        msgs.iter()
            .filter(|m| m.role.as_deref() == Some("inbox"))
            .collect()
    };
    match action {
        ThreadAction::Done => Some(vec![(
            in_inbox(),
            MessageEdit {
                move_to: Some(folders.archive.clone()),
                ..MessageEdit::default()
            },
        )]),
        ThreadAction::Mute { on } => Some(if *on {
            vec![(
                in_inbox(),
                MessageEdit {
                    move_to: Some(folders.archive.clone()),
                    ..MessageEdit::default()
                },
            )]
        } else {
            Vec::new()
        }),
        ThreadAction::Snooze { .. } => Some(vec![(
            in_inbox(),
            MessageEdit {
                move_to: Some(folders.snoozed.clone()),
                ..MessageEdit::default()
            },
        )]),
        ThreadAction::Delete => Some(vec![(
            msgs.iter().filter(|m| m.mailbox != folders.trash).collect(),
            MessageEdit {
                move_to: Some(folders.trash.clone()),
                ..MessageEdit::default()
            },
        )]),
        ThreadAction::Label { label, on } => {
            if !*on {
                return Some(Vec::new());
            }
            Some(vec![(
                msgs.iter()
                    .filter(|m| {
                        matches!(m.role.as_deref(), None | Some("inbox") | Some("archive"))
                            && m.mailbox != *label
                    })
                    .collect(),
                MessageEdit {
                    move_to: Some(label.clone()),
                    ..MessageEdit::default()
                },
            )])
        }
        ThreadAction::Star { .. } | ThreadAction::Read { .. } | ThreadAction::Unsnooze => None,
    }
}

fn plan_action<'a>(
    action: &ThreadAction,
    msgs: &'a [ActionMessage],
    folders: Option<&Folders>,
) -> Vec<(Vec<&'a ActionMessage>, MessageEdit)> {
    if let Some(f) = folders
        && let Some(plan) = plan_folder_action(action, msgs, f)
    {
        return plan;
    }
    let labelled: Vec<&ActionMessage> = msgs
        .iter()
        .filter(|m| m.role.as_deref() != Some("inbox"))
        .collect();
    let in_inbox: Vec<&ActionMessage> = labelled
        .iter()
        .copied()
        .filter(|m| m.labels.iter().any(|l| l == INBOX_LABEL))
        .collect();
    let latest = msgs.last();

    match action {
        ThreadAction::Done => vec![(
            in_inbox,
            MessageEdit {
                remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                ..MessageEdit::default()
            },
        )],
        ThreadAction::Label { label, on } => {
            let pick = if *on {
                labelled
                    .into_iter()
                    .filter(|m| !m.labels.iter().any(|l| l == label))
                    .collect()
            } else {
                labelled
                    .into_iter()
                    .filter(|m| m.labels.iter().any(|l| l == label))
                    .collect()
            };
            let edit = if *on {
                MessageEdit {
                    add_labels: Some(vec![label.clone()]),
                    ..MessageEdit::default()
                }
            } else {
                MessageEdit {
                    remove_labels: Some(vec![label.clone()]),
                    ..MessageEdit::default()
                }
            };
            vec![(pick, edit)]
        }
        ThreadAction::Snooze { .. } => vec![(
            in_inbox,
            MessageEdit {
                remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                add_labels: Some(vec![SNOOZED_LABEL.to_string()]),
                ..MessageEdit::default()
            },
        )],
        ThreadAction::Unsnooze => Vec::new(),
        ThreadAction::Mute { on } => {
            if *on {
                vec![(
                    in_inbox,
                    MessageEdit {
                        remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                        ..MessageEdit::default()
                    },
                )]
            } else {
                Vec::new()
            }
        }
        ThreadAction::Delete => vec![
            (
                labelled,
                MessageEdit {
                    add_labels: Some(vec![TRASH_LABEL.to_string()]),
                    ..MessageEdit::default()
                },
            ),
            (
                in_inbox,
                MessageEdit {
                    remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                    ..MessageEdit::default()
                },
            ),
        ],
        ThreadAction::Star { on } => {
            if *on {
                let pick = if msgs.iter().any(|m| m.starred) {
                    Vec::new()
                } else {
                    latest.into_iter().collect()
                };
                vec![(
                    pick,
                    MessageEdit {
                        add_flags: Some(vec![FLAGGED_FLAG.to_string()]),
                        ..MessageEdit::default()
                    },
                )]
            } else {
                vec![(
                    msgs.iter().filter(|m| m.starred).collect(),
                    MessageEdit {
                        remove_flags: Some(vec![FLAGGED_FLAG.to_string()]),
                        ..MessageEdit::default()
                    },
                )]
            }
        }
        ThreadAction::Read { on } => {
            if *on {
                vec![(
                    msgs.iter().filter(|m| m.unread).collect(),
                    MessageEdit {
                        add_flags: Some(vec![SEEN_FLAG.to_string()]),
                        ..MessageEdit::default()
                    },
                )]
            } else {
                let pick = if msgs.iter().any(|m| m.unread) {
                    Vec::new()
                } else {
                    latest.into_iter().collect()
                };
                vec![(
                    pick,
                    MessageEdit {
                        remove_flags: Some(vec![SEEN_FLAG.to_string()]),
                        ..MessageEdit::default()
                    },
                )]
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn queue_change_tx(
    conn: &Connection,
    account_id: &str,
    thread_key: &str,
    mailbox: &str,
    uids: &[u32],
    edit: &MessageEdit,
    now_ms: i64,
    send_after: i64,
) -> rusqlite::Result<i64> {
    let uids_json = serde_json::to_string(uids).unwrap_or_else(|_| "[]".to_string());
    let edit_json = serde_json::to_string(edit).unwrap_or_else(|_| "{}".to_string());
    conn.execute(
        "INSERT INTO pending_changes(account_id, thread_key, mailbox, uids_json, edit_json, created_at, send_after)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![account_id, thread_key, mailbox, uids_json, edit_json, now_ms, send_after],
    )?;
    Ok(conn.last_insert_rowid())
}

pub(super) fn edit_messages_tx(
    conn: &Connection,
    account_id: &str,
    mailbox: &str,
    uids: &[u32],
    edit: &MessageEdit,
) -> rusqlite::Result<Vec<String>> {
    if uids.is_empty() {
        return Ok(Vec::new());
    }
    let mut keys = Vec::new();
    let mut seen_keys = HashSet::new();

    if let Some(dest) = edit.move_to.as_deref() {
        let dest_role: Option<String> = conn
            .query_row(
                "SELECT role FROM mailboxes WHERE account_id = ?1 AND path = ?2",
                params![account_id, dest],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let inbox = i64::from(dest_role.as_deref() == Some("inbox"));
        let is_gmail = is_gmail_account(conn, account_id)?;
        let dest_labels_json = if is_gmail {
            None
        } else {
            Some(serde_json::to_string(&[dest]).unwrap_or_else(|_| "[]".to_string()))
        };
        let mut stmt = conn.prepare_cached(
            "UPDATE messages
             SET in_inbox = ?1, labels_json = COALESCE(?2, labels_json)
             WHERE account_id = ?3 AND mailbox = ?4 AND uid = ?5
             RETURNING thread_key",
        )?;
        for &uid in uids {
            let rows = stmt.query_map(
                params![inbox, dest_labels_json, account_id, mailbox, uid as i64],
                |r| r.get::<_, String>(0),
            )?;
            for res in rows {
                let k = res?;
                if seen_keys.insert(k.clone()) {
                    keys.push(k);
                }
            }
        }
        return Ok(keys);
    }

    let box_role: Option<String> = conn
        .query_row(
            "SELECT role FROM mailboxes WHERE account_id = ?1 AND path = ?2",
            params![account_id, mailbox],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let is_inbox_mailbox = box_role.as_deref() == Some("inbox");

    let labels_touched = edit.add_labels.is_some() || edit.remove_labels.is_some();
    let mut get_stmt = conn.prepare_cached(
        "SELECT flags_json, labels_json, thread_key FROM messages
         WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
    )?;
    let mut set_stmt = conn.prepare_cached(
        "UPDATE messages
         SET flags_json = ?1, labels_json = ?2, unread = ?3, starred = ?4, in_inbox = COALESCE(?5, in_inbox)
         WHERE account_id = ?6 AND mailbox = ?7 AND uid = ?8",
    )?;

    for &uid in uids {
        let row: Option<(String, String, String)> = get_stmt
            .query_row(params![account_id, mailbox, uid as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let Some((flags_json, labels_json, thread_key)) = row else {
            continue;
        };
        let cur_flags: Vec<String> = serde_json::from_str(&flags_json).unwrap_or_default();
        let cur_labels: Vec<String> = serde_json::from_str(&labels_json).unwrap_or_default();
        let next_flags = edited_list(
            &cur_flags,
            edit.add_flags.as_deref(),
            edit.remove_flags.as_deref(),
        );
        let next_labels = edited_list(
            &cur_labels,
            edit.add_labels.as_deref(),
            edit.remove_labels.as_deref(),
        );
        let unread = i64::from(!next_flags.iter().any(|f| f == SEEN_FLAG));
        let starred = i64::from(next_flags.iter().any(|f| f == FLAGGED_FLAG));
        let in_inbox = labels_touched
            .then(|| i64::from(is_inbox_mailbox || next_labels.iter().any(|l| l == INBOX_LABEL)));
        set_stmt.execute(params![
            serde_json::to_string(&next_flags).unwrap_or_else(|_| "[]".to_string()),
            serde_json::to_string(&next_labels).unwrap_or_else(|_| "[]".to_string()),
            unread,
            starred,
            in_inbox,
            account_id,
            mailbox,
            uid as i64,
        ])?;
        if seen_keys.insert(thread_key.clone()) {
            keys.push(thread_key);
        }
    }
    Ok(keys)
}

pub(super) fn record_action_tx(
    conn: &Connection,
    key: &str,
    action: &ThreadAction,
    now_ms: i64,
    hold_ms: i64,
    mine: &HashSet<String>,
) -> rusqlite::Result<RecordActionResult> {
    let Some((account_id, thread_key)) = parse_thread_key(key) else {
        return Ok(RecordActionResult::default());
    };
    let msgs: Vec<ActionMessage> = {
        let mut stmt = conn.prepare_cached(
            "SELECT m.mailbox, m.uid, m.labels_json, m.unread, m.starred, mb.role
             FROM messages m
             LEFT JOIN mailboxes mb ON mb.account_id = m.account_id AND mb.path = m.mailbox
             WHERE m.account_id = ?1 AND m.thread_key = ?2
             ORDER BY m.date ASC, m.id ASC",
        )?;
        let rows = stmt.query_map(params![account_id, thread_key], |r| {
            let labels_json: String = r.get(2)?;
            let labels: Vec<String> = serde_json::from_str(&labels_json).unwrap_or_default();
            Ok(ActionMessage {
                mailbox: r.get(0)?,
                uid: r.get::<_, i64>(1)? as u32,
                labels,
                unread: r.get::<_, i64>(3)? != 0,
                starred: r.get::<_, i64>(4)? != 0,
                role: r.get(5)?,
            })
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    if let ThreadAction::Label { label, on: true } = action
        && !label.trim().is_empty()
        && !label.trim().starts_with('\\')
        && is_user_label_folder(label.trim(), None)
    {
        conn.execute(
            "INSERT OR IGNORE INTO mailboxes(account_id, path, role) VALUES (?1, ?2, NULL)",
            params![account_id, label],
        )?;
    }

    if let ThreadAction::Mute { on } = action {
        if *on {
            conn.execute(
                "INSERT INTO muted_threads(account_id, thread_key) VALUES (?1, ?2)
                 ON CONFLICT DO NOTHING",
                params![account_id, thread_key],
            )?;
        } else {
            conn.execute(
                "DELETE FROM muted_threads WHERE account_id = ?1 AND thread_key = ?2",
                params![account_id, thread_key],
            )?;
        }
    }

    let send_after = if matches!(action, ThreadAction::Delete) {
        now_ms + hold_ms
    } else {
        0
    };
    let folders = folders_of(conn, &account_id)?;
    let mut changes = Vec::new();
    let mut inbox_changed = false;

    for (pick, edit) in plan_action(action, &msgs, folders.as_ref()) {
        if pick.is_empty() {
            continue;
        }
        let mut by_mailbox: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for m in pick {
            by_mailbox.entry(m.mailbox.clone()).or_default().push(m.uid);
        }
        for (mailbox, uids) in by_mailbox {
            let id = queue_change_tx(
                conn,
                &account_id,
                &thread_key,
                &mailbox,
                &uids,
                &edit,
                now_ms,
                send_after,
            )?;
            changes.push(PendingChange {
                id,
                account_id: account_id.clone(),
                thread_key: thread_key.clone(),
                mailbox: mailbox.clone(),
                uids: uids.clone(),
                edit: edit.clone(),
                attempts: 0,
            });
            for touched_key in edit_messages_tx(conn, &account_id, &mailbox, &uids, &edit)? {
                if refresh_thread(conn, &account_id, &touched_key, mine)? {
                    inbox_changed = true;
                }
            }
        }
    }

    if matches!(
        action,
        ThreadAction::Done
            | ThreadAction::Delete
            | ThreadAction::Snooze { .. }
            | ThreadAction::Mute { .. }
            | ThreadAction::Label { .. }
    ) {
        conn.execute(
            "UPDATE threads SET reminded_at = NULL
             WHERE account_id = ?1 AND thread_key = ?2 AND reminded_at IS NOT NULL",
            params![account_id, thread_key],
        )?;
    }

    if let ThreadAction::Snooze { until } = action {
        if !changes.is_empty() {
            let ids_json = serde_json::to_string(&changes.iter().map(|c| c.id).collect::<Vec<_>>())
                .unwrap_or_else(|_| "[]".to_string());
            conn.execute(
                "INSERT OR REPLACE INTO snoozes(account_id, thread_key, wake_at, change_ids_json)
                 VALUES (?1, ?2, ?3, ?4)",
                params![account_id, thread_key, until, ids_json],
            )?;
        } else {
            conn.execute(
                "UPDATE snoozes SET wake_at = ?3 WHERE account_id = ?1 AND thread_key = ?2",
                params![account_id, thread_key, until],
            )?;
        }
    }

    Ok(RecordActionResult {
        changes,
        inbox_changed,
    })
}

pub(super) fn list_pending_rows(
    conn: &Connection,
    account_id: &str,
) -> rusqlite::Result<Vec<PendingRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, account_id, thread_key, mailbox, uids_json, edit_json, attempts, send_after
         FROM pending_changes
         WHERE account_id = ?1 AND state = 'pending'
         ORDER BY id",
    )?;
    let rows = stmt.query_map(params![account_id], |r| {
        let uids_json: String = r.get(4)?;
        let edit_json: String = r.get(5)?;
        let uids: Vec<u32> = serde_json::from_str(&uids_json).unwrap_or_default();
        let edit: MessageEdit = serde_json::from_str(&edit_json).unwrap_or_default();
        Ok(PendingRow {
            change: PendingChange {
                id: r.get(0)?,
                account_id: r.get(1)?,
                thread_key: r.get(2)?,
                mailbox: r.get(3)?,
                uids,
                edit,
                attempts: r.get(6)?,
            },
            send_after: r.get(7)?,
        })
    })?;
    rows.collect()
}

pub(super) fn undo_changes_tx(tx: &Connection, ids: &[i64]) -> rusqlite::Result<UndoResult> {
    let mut rows = Vec::new();
    for &id in ids {
        if let Some(c) = load_change_row(tx, id)? {
            rows.push(c);
        }
    }
    let stuck = rows.iter().any(|c| {
        if c.state != "applied" {
            return false;
        }
        let edit: MessageEdit = serde_json::from_str(&c.edit_json).unwrap_or_default();
        let trashed = edit
            .add_labels
            .as_ref()
            .is_some_and(|l| l.iter().any(|x| x == TRASH_LABEL));
        trashed || inverse_change(c, c.result_json.as_deref()).is_none()
    });
    if stuck {
        return Ok(UndoResult {
            accounts: Vec::new(),
            inbox_changed: false,
            undone: false,
        });
    }

    let mine = my_addresses(tx)?;
    let mut sorted = rows;
    sorted.sort_by_key(|a| std::cmp::Reverse(a.id));

    let mut accounts: BTreeSet<AccountId> = BTreeSet::new();
    let mut inbox_changed = false;
    let mut any_undone = false;

    for c in sorted {
        if c.state == "cancelled" || c.state == "undone" {
            continue;
        }
        any_undone = true;
        if c.state == "pending" {
            tx.execute(
                "UPDATE pending_changes SET state = 'cancelled' WHERE id = ?1",
                params![c.id],
            )?;
        } else {
            tx.execute(
                "UPDATE pending_changes SET state = 'undone' WHERE id = ?1",
                params![c.id],
            )?;
            if let Some(mut inv) = inverse_change(&c, c.result_json.as_deref()) {
                if inv.edit.move_to.is_some() {
                    let has_exact: bool = inv.uids.iter().any(|&uid| {
                        tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3)",
                            params![c.account_id, inv.mailbox, uid as i64],
                            |r| r.get::<_, i64>(0),
                        )
                        .unwrap_or(0)
                            != 0
                    });
                    if !has_exact {
                        let mut stmt = tx.prepare_cached(
                            "SELECT uid FROM messages WHERE account_id = ?1 AND thread_key = ?2 AND mailbox = ?3",
                        )?;
                        let actual: Vec<u32> = stmt
                            .query_map(params![c.account_id, c.thread_key, inv.mailbox], |r| {
                                Ok(r.get::<_, i64>(0)? as u32)
                            })?
                            .collect::<rusqlite::Result<_>>()?;
                        if !actual.is_empty() {
                            inv.uids = actual;
                        }
                    }
                }
                queue_change_tx(
                    tx,
                    &c.account_id,
                    &c.thread_key,
                    &inv.mailbox,
                    &inv.uids,
                    &inv.edit,
                    c.created_at,
                    0,
                )?;
                accounts.insert(c.account_id.clone());
            }
        }
        if revert_locally_tx(tx, &c, &mine)? {
            inbox_changed = true;
        }
    }

    Ok(UndoResult {
        accounts: accounts.into_iter().collect(),
        inbox_changed,
        undone: any_undone,
    })
}

fn load_change_row(conn: &Connection, id: i64) -> rusqlite::Result<Option<StoredChangeRow>> {
    conn.query_row(
        "SELECT id, account_id, thread_key, mailbox, uids_json, edit_json, result_json, state, created_at
         FROM pending_changes WHERE id = ?1",
        params![id],
        |r| {
            Ok(StoredChangeRow {
                id: r.get(0)?,
                account_id: r.get(1)?,
                thread_key: r.get(2)?,
                mailbox: r.get(3)?,
                uids_json: r.get(4)?,
                edit_json: r.get(5)?,
                result_json: r.get(6)?,
                state: r.get(7)?,
                created_at: r.get(8)?,
            })
        },
    )
    .optional()
}

fn inverse_change(c: &StoredChangeRow, result_override: Option<&str>) -> Option<InverseSpec> {
    let edit: MessageEdit = serde_json::from_str(&c.edit_json).unwrap_or_default();
    let Some(dest) = edit.move_to.as_ref() else {
        let uids: Vec<u32> = serde_json::from_str(&c.uids_json).unwrap_or_default();
        return Some(InverseSpec {
            mailbox: c.mailbox.clone(),
            uids,
            edit: edit.inverse(),
        });
    };
    let result_raw = result_override.or(c.result_json.as_deref())?;
    let result: ChangeResult = serde_json::from_str(result_raw).ok()?;
    let moved: Vec<u32> = result.moved_uids?.into_iter().filter(|&u| u > 0).collect();
    if moved.is_empty() {
        return None;
    }
    Some(InverseSpec {
        mailbox: dest.clone(),
        uids: moved,
        edit: MessageEdit {
            move_to: Some(c.mailbox.clone()),
            ..MessageEdit::default()
        },
    })
}

fn revert_locally_tx(
    conn: &Connection,
    c: &StoredChangeRow,
    mine: &HashSet<String>,
) -> rusqlite::Result<bool> {
    let edit: MessageEdit = serde_json::from_str(&c.edit_json).unwrap_or_default();
    let uids: Vec<u32> = serde_json::from_str(&c.uids_json).unwrap_or_default();
    let mut keys: BTreeSet<String> = BTreeSet::new();

    if let Some(dest) = edit.move_to.as_deref() {
        let back = MessageEdit {
            move_to: Some(c.mailbox.clone()),
            ..MessageEdit::default()
        };
        for k in edit_messages_tx(conn, &c.account_id, &c.mailbox, &uids, &back)? {
            keys.insert(k);
        }
        if let Some(ref res_json) = c.result_json
            && let Ok(res) = serde_json::from_str::<ChangeResult>(res_json)
            && let Some(moved) = res.moved_uids
        {
            let moved: Vec<u32> = moved.into_iter().filter(|&u| u > 0).collect();
            if !moved.is_empty() {
                for k in edit_messages_tx(conn, &c.account_id, dest, &moved, &back)? {
                    keys.insert(k);
                }
            }
        }
        if keys.is_empty() {
            let mut stmt = conn.prepare_cached(
                "SELECT uid FROM messages WHERE account_id = ?1 AND thread_key = ?2 AND mailbox = ?3",
            )?;
            let actual: Vec<u32> = stmt
                .query_map(params![c.account_id, c.thread_key, dest], |r| {
                    Ok(r.get::<_, i64>(0)? as u32)
                })?
                .collect::<rusqlite::Result<_>>()?;
            if !actual.is_empty() {
                for k in edit_messages_tx(conn, &c.account_id, dest, &actual, &back)? {
                    keys.insert(k);
                }
            }
        }
    } else {
        let inv = edit.inverse();
        for k in edit_messages_tx(conn, &c.account_id, &c.mailbox, &uids, &inv)? {
            keys.insert(k);
        }
    }

    let mut inbox_changed = false;
    for k in keys {
        if refresh_thread(conn, &c.account_id, &k, mine)? {
            inbox_changed = true;
        }
    }
    Ok(inbox_changed)
}

fn is_gmail_account(conn: &Connection, account_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT 1 FROM mailboxes WHERE account_id = ?1 AND role = 'all'",
        params![account_id],
        |_| Ok(true),
    )
    .optional()
    .map(|v| v.unwrap_or(false))
}

fn relocate_moved_messages(
    tx: &Connection,
    account_id: &str,
    thread_key: &str,
    src_mailbox: &str,
    orig_uids: &[u32],
    dest: &str,
    moved_uids: &[u32],
) -> rusqlite::Result<()> {
    let is_gmail = is_gmail_account(tx, account_id)?;
    let dest_in_inbox = i64::from(
        tx.query_row(
            "SELECT role FROM mailboxes WHERE account_id = ?1 AND path = ?2",
            params![account_id, dest],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .as_deref()
            == Some("inbox"),
    );
    let dest_labels_json = if is_gmail {
        None
    } else {
        Some(serde_json::to_string(&[dest]).unwrap_or_else(|_| "[]".to_string()))
    };
    for (&old_uid, &new_uid) in orig_uids.iter().zip(moved_uids.iter()) {
        if new_uid == 0 {
            continue;
        }
        let dest_exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3)",
                params![account_id, dest, new_uid as i64],
                |r| r.get::<_, i64>(0),
            )?
            != 0;
        if dest_exists {
            tx.execute(
                "DELETE FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
                params![account_id, src_mailbox, old_uid as i64],
            )?;
        } else {
            let new_remote_id = if is_gmail {
                None
            } else {
                Some(format!("{dest}:{new_uid}"))
            };
            tx.execute(
                "UPDATE messages
                 SET mailbox = ?1,
                     uid = ?2,
                     remote_id = COALESCE(?3, remote_id),
                     labels_json = COALESCE(?4, labels_json),
                     in_inbox = ?5
                 WHERE account_id = ?6 AND mailbox = ?7 AND uid = ?8",
                params![
                    dest,
                    new_uid as i64,
                    new_remote_id,
                    dest_labels_json,
                    dest_in_inbox,
                    account_id,
                    src_mailbox,
                    old_uid as i64,
                ],
            )?;
        }
    }
    let mine = my_addresses(tx)?;
    let _ = refresh_thread(tx, account_id, thread_key, &mine)?;
    Ok(())
}
