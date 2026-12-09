//! Fake store / seed generator for development and `rune-headless` tests.

use crate::domain::INBOX_LABEL;
use crate::store::{Store, StoreError};
use rusqlite::params;
use std::time::{SystemTime, UNIX_EPOCH};

/// Options controlling fake mailbox seeding.
#[derive(Debug, Clone, Copy)]
pub struct FakeSeedOptions {
    pub account_id: &'static str,
    pub email: &'static str,
    pub message_count: usize,
    pub now_ms: Option<i64>,
}

impl Default for FakeSeedOptions {
    fn default() -> Self {
        Self {
            account_id: "fake:me@example.com",
            email: "me@example.com",
            message_count: 40,
            now_ms: None,
        }
    }
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_700_000_000_000)
}

/// Seeds a demo mailbox into `store` if no `Account` exists yet.
///
/// Mirrors `seedDemo` + `seedNewsletter` from `src/core/fake-provider.ts`, populating
/// `accounts`, `mailboxes`, `messages`, `bodies`, and `threads` inside a single writer transaction.
/// Returns `Ok(true)` if seeded, or `Ok(false)` if the store already contained accounts.
pub fn seed_fake_store_if_empty(store: &Store, opts: FakeSeedOptions) -> Result<bool, StoreError> {
    let now_ms = opts.now_ms.unwrap_or_else(current_epoch_ms);
    let account_id = opts.account_id;
    let email = opts.email;
    let count = opts.message_count;

    store.with_writer(move |conn| {
        let existing: i64 =
            conn.query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))?;
        if existing > 0 {
            return Ok(false);
        }

        let tx = conn.transaction()?;

        tx.execute(
            "INSERT INTO accounts(id, kind, email) VALUES (?1, 'fake', ?2)",
            params![account_id, email],
        )?;

        let mailboxes = [
            ("INBOX", Some("inbox")),
            ("[Gmail]/All Mail", Some("all")),
            ("[Gmail]/Sent Mail", Some("sent")),
            ("[Gmail]/Drafts", Some("drafts")),
            ("Receipts", None),
            ("Travel", None),
            ("Work/Projects", None),
        ];
        for (path, role) in mailboxes {
            tx.execute(
                "INSERT INTO mailboxes(account_id, path, role) VALUES (?1, ?2, ?3)",
                params![account_id, path, role],
            )?;
        }

        const PEOPLE: &[&str] = &[
            "Ada Lovelace",
            "Grace Hopper",
            "Alan Turing",
            "Katherine Johnson",
            "Linus Torvalds",
            "Margaret Hamilton",
        ];
        const TOPICS: &[&str] = &[
            "Quarterly budget",
            "Flight to Lisbon",
            "Release notes",
            "Lunch on Friday",
            "Invoice #4821",
            "Design review",
            "Hotel booking",
            "CI is red again",
        ];

        struct ThreadAcc {
            thread_key: String,
            subject: String,
            from_label: String,
            last_date: i64,
            snippet: String,
            unread: bool,
            starred: bool,
            count: i64,
            is_list: bool,
            sender: String,
            labels_json: &'static str,
        }

        let mut threads: Vec<ThreadAcc> = Vec::new();
        let to_json = format!("[{{\"address\":\"{email}\"}}]");
        let labels_json = serde_json::to_string(&[INBOX_LABEL]).unwrap_or_else(|_| "[]".to_string());

        for i in 0..count {
            let name = PEOPLE[i % PEOPLE.len()];
            let first = name.split(' ').next().unwrap_or("sender").to_ascii_lowercase();
            let sender_addr = format!("{first}@example.com");
            let topic_idx = (i / 3) % TOPICS.len();
            let subject = if i >= 3 * TOPICS.len() {
                format!("{} ({})", TOPICS[topic_idx], i / 3)
            } else {
                TOPICS[topic_idx].to_string()
            };
            let date = now_ms - (i as i64) * 1_200_000;
            let thread_key = format!("t-{}", i / 3);
            let unread = i % 3 == 0;
            let starred = i % 7 == 0;
            let flags_json = match (unread, starred) {
                (true, true) => r#"["\\Flagged"]"#,
                (true, false) => "[]",
                (false, true) => r#"["\\Seen","\\Flagged"]"#,
                (false, false) => r#"["\\Seen"]"#,
            };
            let from_json = format!(r#"{{"name":"{name}","address":"{sender_addr}"}}"#);
            let body_text = format!("Hi,\n\nA note about {}.\n\n{name}", subject.to_ascii_lowercase());
            let snippet = format!("Hi, A note about {}. {name}", subject.to_ascii_lowercase());
            let uid = (i + 1) as i64;
            let remote_id = format!("gm-{uid}");
            let msg_id_header = format!("<fake-all-{uid}@normie.test>");

            let topic_label = if topic_idx == 4 {
                Some("Receipts")
            } else if topic_idx == 1 || topic_idx == 6 {
                Some("Travel")
            } else {
                None
            };
            let msg_labels_json = match topic_label {
                Some(lbl) => {
                    serde_json::to_string(&[INBOX_LABEL, lbl]).unwrap_or_else(|_| labels_json.clone())
                }
                None => labels_json.clone(),
            };

            tx.execute(
                "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, message_id, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread, snippet, has_body, starred, is_list)
                 VALUES (?1, '[Gmail]/All Mail', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1, ?12, ?13, 1, ?14, 0)",
                params![
                    account_id,
                    uid,
                    remote_id,
                    thread_key,
                    msg_id_header,
                    subject,
                    from_json,
                    to_json,
                    date,
                    flags_json,
                    msg_labels_json,
                    i64::from(unread),
                    snippet,
                    i64::from(starred),
                ],
            )?;
            let row_id = tx.last_insert_rowid();
            let raw = format!("Subject: {subject}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body_text}");
            tx.execute(
                "INSERT INTO bodies(message_id, raw, text) VALUES (?1, ?2, ?3)",
                params![row_id, raw.as_bytes(), body_text],
            )?;

            if let Some(acc) = threads.iter_mut().find(|t| t.thread_key == thread_key) {
                acc.count += 1;
                if date > acc.last_date {
                    acc.last_date = date;
                    acc.from_label = name.to_string();
                    acc.snippet = snippet;
                    acc.sender = sender_addr;
                }
                acc.unread |= unread;
                acc.starred |= starred;
            } else {
                let labels = if topic_idx == 4 {
                    "[\"Receipts\"]"
                } else if topic_idx == 1 || topic_idx == 6 {
                    "[\"Travel\"]"
                } else {
                    "[]"
                };
                threads.push(ThreadAcc {
                    thread_key,
                    subject,
                    from_label: name.to_string(),
                    last_date: date,
                    snippet,
                    unread,
                    starred,
                    count: 1,
                    is_list: false,
                    sender: sender_addr,
                    labels_json: labels,
                });
            }
        }

        // Seed The Normie Weekly newsletter as the newest thread (matching seedNewsletter).
        let weekly_uid = (count + 1) as i64;
        let weekly_date = now_ms + 1000;
        let weekly_text = "Hello from Normie. This is an HTML newsletter.";
        let weekly_html = concat!(
            "<style>h1 { color: #d20f39 }</style>\n",
            "<img src=\"cid:weekly-logo@normie.test\" alt=\"Normie\">\n",
            "<h1>Hello from Normie</h1>\n",
            "<p>This is an <b>HTML</b> newsletter. ",
            "<a href=\"https://example.com/read\">Read more</a> or ",
            "<a href=\"javascript:alert(1)\">do not click</a>.</p>\n",
            "<img src=\"https://tracker.example/open.gif\" width=\"1\" height=\"1\">\n",
            "<script>document.title = \"pwned\"</script>",
        );
        // 1x1 PNG inline logo + 16-byte agenda.txt attachment.
        let weekly_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let weekly_agenda_b64 = "MS4gUmV2aWV3IE00CjIuIFNoaXAgIzE1OQo="; // "1. Review M4\n2. Ship #159\n" (26 bytes)
        let weekly_raw = format!(
            "Subject: The Normie Weekly\r\n\
             From: Normie Weekly <weekly@example.com>\r\n\
             List-Unsubscribe: <https://example.com/unsubscribe>\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=\"normie-mix\"\r\n\
             \r\n\
             --normie-mix\r\n\
             Content-Type: multipart/related; boundary=\"normie-rel\"\r\n\
             \r\n\
             --normie-rel\r\n\
             Content-Type: multipart/alternative; boundary=\"normie-alt\"\r\n\
             \r\n\
             --normie-alt\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             \r\n\
             {weekly_text}\r\n\
             --normie-alt\r\n\
             Content-Type: text/html; charset=utf-8\r\n\
             \r\n\
             {weekly_html}\r\n\
             --normie-alt--\r\n\
             --normie-rel\r\n\
             Content-Type: image/png; name=\"logo.png\"\r\n\
             Content-Transfer-Encoding: base64\r\n\
             Content-ID: <weekly-logo@normie.test>\r\n\
             Content-Disposition: inline; filename=\"logo.png\"\r\n\
             \r\n\
             {weekly_png_b64}\r\n\
             --normie-rel--\r\n\
             --normie-mix\r\n\
             Content-Type: text/plain; name=\"agenda.txt\"\r\n\
             Content-Transfer-Encoding: base64\r\n\
             Content-Disposition: attachment; filename=\"agenda.txt\"\r\n\
             \r\n\
             {weekly_agenda_b64}\r\n\
             --normie-mix--\r\n"
        );
        let parsed_weekly = crate::mime::parse_message_body(weekly_raw.as_bytes());
        let resolved_weekly_html = parsed_weekly.html.as_deref().unwrap_or(weekly_html);
        let weekly_attachments = serde_json::to_string(&parsed_weekly.attachments)
            .unwrap_or_else(|_| "[]".to_string());
        tx.execute(
            "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, message_id, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread, snippet, has_body, starred, is_list)
             VALUES (?1, '[Gmail]/All Mail', ?2, ?3, 't-weekly', '<fake-weekly@normie.test>', 'The Normie Weekly', '{\"name\":\"Normie Weekly\",\"address\":\"weekly@example.com\"}', ?4, ?5, '[]', ?6, 1, 1, ?7, 1, 0, 1)",
            params![
                account_id,
                weekly_uid,
                format!("gm-{weekly_uid}"),
                to_json,
                weekly_date,
                labels_json,
                weekly_text,
            ],
        )?;
        let weekly_msg_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO bodies(message_id, raw, text, html, attachments_json) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                weekly_msg_id,
                weekly_raw.as_bytes(),
                weekly_text,
                resolved_weekly_html,
                weekly_attachments,
            ],
        )?;
        threads.push(ThreadAcc {
            thread_key: "t-weekly".to_string(),
            subject: "The Normie Weekly".to_string(),
            from_label: "Normie Weekly".to_string(),
            last_date: weekly_date,
            snippet: weekly_text.to_string(),
            unread: true,
            starred: false,
            count: 1,
            is_list: true,
            sender: "weekly@example.com".to_string(),
            labels_json: "[]",
        });

        for t in threads {
            tx.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?10, ?11, ?12)",
                params![
                    account_id,
                    t.thread_key,
                    t.subject,
                    t.from_label,
                    t.last_date,
                    t.snippet,
                    i64::from(t.unread),
                    t.count,
                    i64::from(t.starred),
                    i64::from(t.is_list),
                    t.sender,
                    t.labels_json,
                ],
            )?;
        }

        crate::store::actor::rebuild_contacts_tx(&tx)?;
        tx.commit()?;
        Ok(true)
    })
}
