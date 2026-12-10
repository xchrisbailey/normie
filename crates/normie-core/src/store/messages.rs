//! Per-message reads and body storage for the Reader and reply context.

use crate::domain::Address;
use crate::mime::{
    AttachmentContent, ParsedBody, extract_attachment_content, parse_message_body,
    parse_original_from_raw,
};
use crate::reply::Original;
use crate::store::actor::{MessageLocator, Store, StoreError};
use rusqlite::{OptionalExtension, params};

impl Store {
    /// Returns server coordinates (`account_id`, `mailbox`, `uid`) for `message_id`.
    pub fn message_locator(&self, message_id: i64) -> Result<Option<MessageLocator>, StoreError> {
        self.with_reader(move |conn| {
            conn.query_row(
                "SELECT id, account_id, mailbox, uid FROM messages WHERE id = ?1",
                params![message_id],
                |r| {
                    let uid_i64: i64 = r.get(3)?;
                    Ok(MessageLocator {
                        id: r.get(0)?,
                        account_id: r.get(1)?,
                        mailbox: r.get(2)?,
                        uid: u32::try_from(uid_i64).unwrap_or(0),
                    })
                },
            )
            .optional()
        })
    }

    /// Returns stored raw RFC 5322 bytes for `message_id`, if present in `bodies`.
    pub fn message_raw_bytes(&self, message_id: i64) -> Result<Option<Vec<u8>>, StoreError> {
        self.with_reader(move |conn| {
            conn.query_row(
                "SELECT raw FROM bodies WHERE message_id = ?1",
                params![message_id],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map(|opt| opt.filter(|b| !b.is_empty()))
        })
    }

    /// Extracts decoded attachment bytes for `(message_id, index)` from local `bodies.raw`.
    pub fn message_attachment(
        &self,
        message_id: i64,
        index: usize,
    ) -> Result<Option<AttachmentContent>, StoreError> {
        let Some(raw) = self.message_raw_bytes(message_id)? else {
            return Ok(None);
        };
        Ok(extract_attachment_content(&raw, index))
    }

    /// Loads [`Original`] reply/forward context for a single `message_id`, merging SQLite metadata
    /// with full RFC 5322 headers (`Reply-To`, `Cc`, `References`, `Delivered-To`, attachments).
    pub fn message_original(
        &self,
        message_id: i64,
        with_attachments: bool,
    ) -> Result<Option<Original>, StoreError> {
        let row = self.with_reader(move |conn| {
            conn.query_row(
                "SELECT m.message_id, m.from_json, m.to_json, m.subject, m.date, b.text, b.raw
                 FROM messages m
                 LEFT JOIN bodies b ON b.message_id = m.id
                 WHERE m.id = ?1",
                params![message_id],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<Vec<u8>>>(6)?,
                    ))
                },
            )
            .optional()
        })?;
        let Some((msg_id, from_json, to_json, subject, date_ms, text, raw)) = row else {
            return Ok(None);
        };
        let from: Option<Address> = from_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        let to: Vec<Address> = serde_json::from_str(&to_json).unwrap_or_default();
        let known = Original {
            message_id: msg_id.filter(|s| !s.trim().is_empty()),
            references: Vec::new(),
            from,
            reply_to: Vec::new(),
            to,
            cc: Vec::new(),
            delivered_to: Vec::new(),
            subject,
            date_ms,
            text: text.unwrap_or_default(),
            attachments: Vec::new(),
        };
        let Some(raw_bytes) = raw.filter(|b| !b.is_empty()) else {
            return Ok(Some(known));
        };
        let Some(read) = parse_original_from_raw(&raw_bytes, with_attachments) else {
            return Ok(Some(known));
        };
        Ok(Some(Original {
            message_id: read.message_id.or(known.message_id),
            references: read.references,
            from: read.from.or(known.from),
            reply_to: read.reply_to,
            to: if read.to.is_empty() {
                known.to
            } else {
                read.to
            },
            cc: read.cc,
            delivered_to: read.delivered_to,
            subject: if read.subject.is_empty() {
                known.subject
            } else {
                read.subject
            },
            date_ms: if read.date_ms == 0 {
                known.date_ms
            } else {
                read.date_ms
            },
            text: if read.text.is_empty() {
                known.text
            } else {
                read.text
            },
            attachments: read.attachments,
        }))
    }

    /// Loads [`Original`] reply/forward context for the latest message in `(account_id, thread_key)`.
    pub fn latest_thread_original(
        &self,
        account_id: &str,
        thread_key: &str,
        with_attachments: bool,
    ) -> Result<Option<Original>, StoreError> {
        let account_id = account_id.to_string();
        let thread_key = thread_key.to_string();
        let latest_id = self.with_reader(move |conn| {
            conn.query_row(
                "SELECT id FROM messages
                 WHERE account_id = ?1 AND thread_key = ?2
                 ORDER BY date DESC, id DESC LIMIT 1",
                params![account_id, thread_key],
                |r| r.get::<_, i64>(0),
            )
            .optional()
        })?;
        match latest_id {
            Some(id) => self.message_original(id, with_attachments),
            None => Ok(None),
        }
    }

    /// Persists fetched RFC 5322 raw bytes for `message_id`, extracting `text`, `html` (with
    /// inline `cid:` images embedded as `data:` URIs), and `attachments_json`.
    pub fn store_message_body_raw(
        &self,
        message_id: i64,
        raw: &[u8],
    ) -> Result<ParsedBody, StoreError> {
        let parsed = parse_message_body(raw);
        let raw_owned = raw.to_vec();
        let text = parsed.text.clone().unwrap_or_default();
        let html = parsed.html.clone().unwrap_or_default();
        let attachments_json =
            serde_json::to_string(&parsed.attachments).unwrap_or_else(|_| "[]".to_string());

        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO bodies(message_id, raw, text, html, attachments_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(message_id) DO UPDATE SET
                   raw = excluded.raw,
                   text = excluded.text,
                   html = excluded.html,
                   attachments_json = excluded.attachments_json",
                params![message_id, raw_owned, text, html, attachments_json],
            )?;
            tx.execute(
                "UPDATE messages SET has_body = 1 WHERE id = ?1",
                params![message_id],
            )?;
            tx.commit()?;
            Ok(())
        })?;

        Ok(parsed)
    }
}
