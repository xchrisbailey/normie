use normie_core::domain::{AccountKind, Address, Mailbox, MailboxRole, RemoteHeader};
use normie_core::search::{SearchField, SearchTerm, fts_query, parse_search_query, server_query};
use normie_core::store::{ApplyChangesBatch, BodyInput, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDb {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-search-test-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("normie.sqlite");
        Self { dir, db }
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn parses_structured_operators_phrases_and_dates() {
    let q = parse_search_query(
        r#"from:ada to:me@example.com subject:"Quarterly budget" label:Receipts is:unread is:starred has:attachment after:2026-12-01 before:2026/12/15 "exact phrase" prop"#,
    );

    assert_eq!(
        q.terms,
        vec![
            SearchTerm {
                field: Some(SearchField::From),
                text: "ada".to_string(),
                is_phrase: false,
            },
            SearchTerm {
                field: Some(SearchField::To),
                text: "me@example.com".to_string(),
                is_phrase: false,
            },
            SearchTerm {
                field: Some(SearchField::Subject),
                text: "Quarterly budget".to_string(),
                is_phrase: true,
            },
            SearchTerm {
                field: None,
                text: "exact phrase".to_string(),
                is_phrase: true,
            },
            SearchTerm {
                field: None,
                text: "prop".to_string(),
                is_phrase: false,
            },
        ]
    );
    assert_eq!(q.labels, vec!["Receipts".to_string()]);
    assert_eq!(q.unread, Some(true));
    assert_eq!(q.starred, Some(true));
    assert_eq!(q.has_attachment, Some(true));
    // 2026-12-01T00:00:00Z = 1796083200000 ms
    assert_eq!(q.after_ms, Some(1_796_083_200_000));
    // 2026-12-15T00:00:00Z = 1797292800000 ms
    assert_eq!(q.before_ms, Some(1_797_292_800_000));
}

#[test]
fn builds_safe_fts5_match_expressions_with_prefix_and_phrase_semantics() {
    assert_eq!(fts_query("   "), None);
    assert_eq!(fts_query("---"), None);
    assert_eq!(fts_query("is:unread label:Receipts"), None);

    // Words match as prefix; quoted phrases match exactly; cc: maps to recipients.
    assert_eq!(
        fts_query(r#"from:"Ada Lovelace" cc:bob subject:review "due soon" prop"#),
        Some(
            r#"sender : "Ada Lovelace" AND recipients : "bob"* AND subject : "review"* AND "due soon" AND "prop"*"#
                .to_string()
        )
    );

    // FTS5 keywords and quotes are safely quoted so nothing is interpreted as FTS syntax.
    assert_eq!(
        fts_query(r#"NOT OR say"hi 10:30"#),
        Some(r#""NOT"* AND "OR"* AND "say""hi"* AND "10:30"*"#.to_string())
    );
}

#[test]
fn server_query_retains_raw_and_structured_filters() {
    assert_eq!(server_query("   "), None);

    let sq = server_query(r#"from:ada is:read has:attachment after:2026-12-01 "hello world""#)
        .expect("non-empty server query");
    assert_eq!(
        sq.raw,
        r#"from:ada is:read has:attachment after:2026-12-01 "hello world""#
    );
    assert_eq!(sq.unread, Some(false));
    assert_eq!(sq.has_attachment, Some(true));
    assert_eq!(sq.after_ms, Some(1_796_083_200_000));
    assert_eq!(sq.terms.len(), 2);
}

#[test]
fn store_fts5_search_matches_structured_operators_bodies_attachments_and_account_scope() {
    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();

    let gmail = "gmail:me@gmail.com";
    let icloud = "imap:me@icloud.com";
    store
        .upsert_account(gmail, AccountKind::Gmail, "me@gmail.com")
        .unwrap();
    store
        .upsert_account(icloud, AccountKind::Imap, "me@icloud.com")
        .unwrap();
    store
        .set_mailboxes(
            gmail,
            &[Mailbox {
                path: "[Gmail]/All Mail".to_string(),
                role: Some(MailboxRole::All),
            }],
        )
        .unwrap();
    store
        .set_mailboxes(
            icloud,
            &[
                Mailbox {
                    path: "INBOX".to_string(),
                    role: Some(MailboxRole::Inbox),
                },
                Mailbox {
                    path: "Archive".to_string(),
                    role: Some(MailboxRole::Archive),
                },
            ],
        )
        .unwrap();

    // Dec 1, 2026: 1796083200000; Dec 5, 2026: 1796428800000; Dec 10, 2026: 1796860800000
    let dec1 = 1_796_083_200_000_i64 + 3_600_000;
    let dec5 = 1_796_428_800_000_i64 + 3_600_000;
    let dec10 = 1_796_860_800_000_i64 + 3_600_000;

    store
        .apply_changes(
            gmail,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                headers: vec![
                    RemoteHeader {
                        uid: 1,
                        remote_id: "g-1".to_string(),
                        thread_id: Some("thr-g1".to_string()),
                        message_id: Some("<g1@gmail.com>".to_string()),
                        in_reply_to: None,
                        references: None,
                        subject: "Quarterly budget".to_string(),
                        from: Some(Address {
                            name: Some("Ada Lovelace".to_string()),
                            address: "ada@example.com".to_string(),
                        }),
                        to: vec![Address {
                            name: Some("Team".to_string()),
                            address: "team@gmail.com".to_string(),
                        }],
                        date: dec1,
                        flags: vec![],                        // unread
                        labels: vec!["Receipts".to_string()], // archived (no \Inbox)
                        is_list: Some(false),
                    },
                    RemoteHeader {
                        uid: 2,
                        remote_id: "g-2".to_string(),
                        thread_id: Some("thr-g2".to_string()),
                        message_id: Some("<g2@gmail.com>".to_string()),
                        in_reply_to: None,
                        references: None,
                        subject: "Flight to Lisbon".to_string(),
                        from: Some(Address {
                            name: Some("Grace Hopper".to_string()),
                            address: "grace@example.com".to_string(),
                        }),
                        to: vec![Address {
                            name: None,
                            address: "me@gmail.com".to_string(),
                        }],
                        date: dec10,
                        flags: vec!["\\Seen".to_string(), "\\Flagged".to_string()],
                        labels: vec!["\\Inbox".to_string(), "Travel".to_string()],
                        is_list: Some(false),
                    },
                ],
                ..Default::default()
            },
            dec10,
        )
        .unwrap();

    // Put body with attachment on uid 1
    let raw_with_att = b"From: Ada Lovelace <ada@example.com>\r\n\
Subject: Quarterly budget\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
--b\r\nContent-Type: text/plain\r\n\r\nPlease see the phoenix spreadsheet.\r\n\
--b\r\nContent-Type: text/plain; name=\"q4.csv\"\r\nContent-Disposition: attachment; filename=\"q4.csv\"\r\n\r\na,b\r\n--b--\r\n";

    store
        .put_bodies(
            gmail,
            "[Gmail]/All Mail",
            &[
                BodyInput {
                    uid: 1,
                    raw: raw_with_att.to_vec(),
                    text: "Please see the phoenix spreadsheet.".to_string(),
                },
                BodyInput {
                    uid: 2,
                    raw: b"Subject: Flight to Lisbon\r\n\r\nBoarding pass attached in portal."
                        .to_vec(),
                    text: "Boarding pass attached in portal.".to_string(),
                },
            ],
        )
        .unwrap();

    // Second account message on Dec 5
    store
        .apply_changes(
            icloud,
            "Archive",
            &ApplyChangesBatch {
                headers: vec![RemoteHeader {
                    uid: 10,
                    remote_id: "Archive:10".to_string(),
                    thread_id: None,
                    message_id: Some("<ic10@icloud.com>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "Quarterly roadmap".to_string(),
                    from: Some(Address {
                        name: Some("Alan Turing".to_string()),
                        address: "alan@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "me@icloud.com".to_string(),
                    }],
                    date: dec5,
                    flags: vec!["\\Seen".to_string()],
                    labels: vec!["Archive".to_string()],
                    is_list: Some(false),
                }],
                ..Default::default()
            },
            dec5,
        )
        .unwrap();

    // Prefix & body match (including archived mail)
    let res = store.search("phoen", None, 50).unwrap();
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].thread_key, "thr-g1");

    // Quoted phrase match
    assert_eq!(
        store
            .search(r#""phoenix spreadsheet""#, None, 50)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .search(r#""spreadsheet phoenix""#, None, 50)
            .unwrap()
            .len(),
        0
    );

    // Account scope filtering
    let all_quarterly = store.search("subject:Quarterly", None, 50).unwrap();
    assert_eq!(all_quarterly.len(), 2);
    // Ordered newest first (Dec 5 icloud before Dec 1 gmail)
    assert_eq!(all_quarterly[0].account_id, icloud);
    assert_eq!(all_quarterly[1].account_id, gmail);

    let scoped = store.search("subject:Quarterly", Some(gmail), 50).unwrap();
    assert_eq!(scoped.len(), 1);
    assert_eq!(scoped[0].account_id, gmail);

    // from:, to:, label:, is:unread, is:starred, has:attachment, after:, before:
    assert_eq!(store.search("from:ada", None, 50).unwrap().len(), 1);
    assert_eq!(
        store.search("to:team@gmail.com", None, 50).unwrap().len(),
        1
    );
    assert_eq!(store.search("label:Receipts", None, 50).unwrap().len(), 1);
    assert_eq!(store.search("label:Archive", None, 50).unwrap().len(), 1);
    assert_eq!(store.search("is:unread", None, 50).unwrap().len(), 1);
    assert_eq!(store.search("is:starred", None, 50).unwrap().len(), 1);
    assert_eq!(store.search("has:attachment", None, 50).unwrap().len(), 1);
    assert_eq!(
        store
            .search("has:attachment", Some(icloud), 50)
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        store
            .search("after:2026-12-04 before:2026-12-09", None, 50)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store.search("after:2026-12-09", None, 50).unwrap()[0].thread_key,
        "thr-g2"
    );
}

#[test]
fn fts_query_strips_embedded_nul_bytes_so_sqlite_never_errors() {
    assert_eq!(fts_query("\0"), None);
    assert_eq!(fts_query("a\0"), Some("\"a\"*".to_string()));
    assert_eq!(
        fts_query("from:\"ada\0\""),
        Some("sender : \"ada\"".to_string())
    );

    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let rows = store.search("a\0", None, 50).unwrap();
    assert!(rows.is_empty());
    store.close().unwrap();
}
