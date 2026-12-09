//! Deterministic seeded synthetic SQLite fixture generator for CI and local smoke runs.

use crate::error::BenchError;
use normie_core::domain::INBOX_LABEL;
use normie_core::store::Store;
use rusqlite::params;
use std::path::{Path, PathBuf};

/// Summary of a generated synthetic SQLite store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntheticStoreStats {
    pub path: PathBuf,
    pub message_count: usize,
    pub thread_count: usize,
    pub inbox_thread_count: usize,
    pub account_count: usize,
}

/// Removes any existing SQLite file and WAL/SHM sidecars at `path`.
pub fn remove_sqlite_files(path: &Path) -> Result<(), BenchError> {
    for suffix in ["", "-wal", "-shm"] {
        let candidate = PathBuf::from(format!("{}{suffix}", path.display()));
        if candidate.exists() {
            std::fs::remove_file(&candidate)?;
        }
    }
    Ok(())
}

/// Generates a deterministic seeded SQLite mailbox database at `path` with `message_count` messages
/// across two `Account`s (`fake:me@example.com` and `fake:work@acme.com`), HTML newsletters,
/// VIP senders, and `Split`-matching `Label`s.
pub fn generate_synthetic_store(
    path: &Path,
    message_count: usize,
) -> Result<SyntheticStoreStats, BenchError> {
    if message_count == 0 {
        return Err(BenchError::Precondition(
            "synthetic store message_count must be > 0".to_string(),
        ));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    remove_sqlite_files(path)?;

    let store = Store::open(path)?;
    const NOW_MS: i64 = 1_764_158_400_000;
    const ACCOUNTS: [(&str, &str); 2] = [
        ("fake:me@example.com", "me@example.com"),
        ("fake:work@acme.com", "work@acme.com"),
    ];
    const PEOPLE: [(&str, &str); 8] = [
        ("Ada Lovelace", "ada@example.com"),
        ("Grace Hopper", "grace@example.com"),
        ("Alan Turing", "alan@example.com"),
        ("Katherine Johnson", "katherine@example.com"),
        ("Linus Torvalds", "linus@example.com"),
        ("Margaret Hamilton", "margaret@example.com"),
        ("CEO", "ceo@acme.com"),
        ("Billing", "billing@cloud.test"),
    ];
    const TOPICS: [&str; 10] = [
        "Quarterly budget",
        "Flight to Lisbon",
        "Release notes",
        "Lunch on Friday",
        "Invoice",
        "Design review",
        "Hotel booking",
        "CI is red again",
        "Offsite agenda",
        "Contract renewal",
    ];

    let (thread_count, inbox_thread_count) = store.with_writer(move |conn| {
        let tx = conn.transaction()?;

        for (acct_id, email) in ACCOUNTS {
            tx.execute(
                "INSERT INTO accounts(id, kind, email) VALUES (?1, 'fake', ?2)",
                params![acct_id, email],
            )?;
            for (mailbox, role) in [
                ("INBOX", Some("inbox")),
                ("[Gmail]/All Mail", Some("all")),
                ("[Gmail]/Sent Mail", Some("sent")),
                ("Receipts", None),
                ("Travel", None),
            ] {
                tx.execute(
                    "INSERT INTO mailboxes(account_id, path, role) VALUES (?1, ?2, ?3)",
                    params![acct_id, mailbox, role],
                )?;
            }
        }

        tx.execute("INSERT OR IGNORE INTO vip(address) VALUES ('ada@example.com')", [])?;
        tx.execute("INSERT OR IGNORE INTO vip(address) VALUES ('ceo@acme.com')", [])?;
        tx.execute(
            "INSERT OR IGNORE INTO contacts(address, name, sent_count, seen_count, last_at) VALUES ('grace@example.com', 'Grace Hopper', 4, 1, ?1)",
            params![NOW_MS],
        )?;

        struct ThreadSeed {
            account_id: &'static str,
            thread_key: String,
            subject: String,
            from_label: &'static str,
            last_date: i64,
            snippet: String,
            unread: bool,
            starred: bool,
            count: i64,
            in_inbox: bool,
            is_list: bool,
            sender: &'static str,
            labels_json: &'static str,
        }

        let mut threads: Vec<ThreadSeed> = Vec::with_capacity(message_count / 3 + 2);
        let inbox_labels_json =
            serde_json::to_string(&[INBOX_LABEL]).unwrap_or_else(|_| "[]".to_string());

        {
            let mut insert_msg = tx.prepare_cached(
                "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, message_id, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread, snippet, has_body, starred, is_list)
                 VALUES (?1, '[Gmail]/All Mail', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 1, ?15, ?16)",
            )?;
            let mut insert_body = tx.prepare_cached(
                "INSERT INTO bodies(message_id, raw, text, html) VALUES (?1, ?2, ?3, ?4)",
            )?;

            for i in 0..message_count {
                let thread_idx = i / 3;
                let (acct_id, acct_email) = ACCOUNTS[thread_idx % ACCOUNTS.len()];
                let (person_name, person_addr) = PEOPLE[i % PEOPLE.len()];
                let topic = TOPICS[thread_idx % TOPICS.len()];
                let subject = format!("{topic} #{thread_idx}");
                let thread_key = format!("t-{thread_idx}");
                let uid = (i + 1) as i64;
                let remote_id = format!("gm-{uid}");
                let message_id = format!("<synth-{uid}@normie.bench>");
                let date = NOW_MS - (i as i64) * 60_000;
                // Keep 2/3 of threads in the Inbox so virtualized scrolling, splits, and Done triage
                // all operate on dense datasets even for small CI counts.
                let in_inbox = thread_idx % 3 != 2;
                let unread = i % 4 == 0;
                let starred = i % 9 == 0;
                let is_list = thread_idx % 4 == 1;
                let flags_json = match (unread, starred) {
                    (true, true) => r#"["\\Flagged"]"#,
                    (true, false) => "[]",
                    (false, true) => r#"["\\Seen","\\Flagged"]"#,
                    (false, false) => r#"["\\Seen"]"#,
                };
                let labels_json = if in_inbox {
                    inbox_labels_json.as_str()
                } else {
                    "[\"Archive\"]"
                };
                let from_json =
                    format!(r#"{{"name":"{person_name}","address":"{person_addr}"}}"#);
                let to_json = format!(r#"[{{"address":"{acct_email}"}}]"#);
                let body_text = format!(
                    "Hi,\n\nStatus update regarding {subject}. Please review the attached schedule numbers.\n\nThanks,\n{person_name}"
                );
                let snippet = format!("Hi, Status update regarding {subject}. Please review...");
                let html_body = if i % 2 == 0 {
                    Some(format!(
                        "<style>.wrap{{font-family:sans-serif;color:#222}}</style><div class=\"wrap\"><h2>{subject}</h2><p>{body_text}</p><img src=\"https://cdn.example.com/{i}.png\" width=\"120\" height=\"40\"><a href=\"https://example.com/t/{thread_idx}\">Open</a></div>"
                    ))
                } else {
                    None
                };
                let raw = format!(
                    "Subject: {subject}\r\nFrom: {person_name} <{person_addr}>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body_text}"
                );

                insert_msg.execute(params![
                    acct_id,
                    uid,
                    remote_id,
                    thread_key,
                    message_id,
                    subject,
                    from_json,
                    to_json,
                    date,
                    flags_json,
                    labels_json,
                    i64::from(in_inbox),
                    i64::from(unread),
                    snippet,
                    i64::from(starred),
                    i64::from(is_list),
                ])?;
                let row_id = tx.last_insert_rowid();
                insert_body.execute(params![row_id, raw.as_bytes(), body_text, html_body])?;

                if let Some(last) = threads.last_mut()
                    && last.thread_key == thread_key
                    && last.account_id == acct_id
                {
                    last.count += 1;
                    last.unread |= unread;
                    last.starred |= starred;
                    if date > last.last_date {
                        last.last_date = date;
                        last.from_label = person_name;
                        last.snippet = snippet;
                        last.sender = person_addr;
                    }
                } else {
                    let thread_labels = if topic == "Invoice" {
                        "[\"Receipts\"]"
                    } else if topic == "Flight to Lisbon" || topic == "Hotel booking" {
                        "[\"Travel\"]"
                    } else {
                        "[]"
                    };
                    threads.push(ThreadSeed {
                        account_id: acct_id,
                        thread_key,
                        subject,
                        from_label: person_name,
                        last_date: date,
                        snippet,
                        unread,
                        starred,
                        count: 1,
                        in_inbox,
                        is_list,
                        sender: person_addr,
                        labels_json: thread_labels,
                    });
                }
            }
        }

        let thread_count = threads.len();
        let mut inbox_thread_count = 0usize;
        {
            let mut insert_thread = tx.prepare_cached(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )?;
            for t in &threads {
                if t.in_inbox {
                    inbox_thread_count += 1;
                }
                insert_thread.execute(params![
                    t.account_id,
                    t.thread_key,
                    t.subject,
                    t.from_label,
                    t.last_date,
                    t.snippet,
                    i64::from(t.unread),
                    t.count,
                    i64::from(t.in_inbox),
                    i64::from(t.starred),
                    i64::from(t.is_list),
                    t.sender,
                    t.labels_json,
                ])?;
            }
        }

        tx.commit()?;
        Ok((thread_count, inbox_thread_count))
    })?;

    // Fold WAL back into the main sqlite file so copying just `path` includes all seeded data.
    store.with_writer(|conn| {
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    })?;
    store.close()?;

    Ok(SyntheticStoreStats {
        path: path.to_path_buf(),
        message_count,
        thread_count,
        inbox_thread_count,
        account_count: ACCOUNTS.len(),
    })
}
