use normie_core::domain::{
    Account, AccountKind, AccountStatus, Address, AttachmentPayload, Identity,
};
use normie_core::mime::parse_original_from_raw;
use normie_core::reply::{Original, ReplyKind, plan_reply_with_date, prefixed, select_identity};
use normie_core::safe_storage::{
    AccountIdentityRecord, AccountRecord, ElectronAccountStatus, read_accounts_file,
    save_account_identities, write_accounts_file,
};
use normie_core::store::{ApplyChangesBatch, BodyInput, Store};

fn addr(name: Option<&str>, email: &str) -> Address {
    Address {
        name: name.map(ToString::to_string),
        address: email.to_string(),
    }
}

#[test]
fn prefixed_adds_and_deduplicates_re_and_fwd() {
    assert_eq!(prefixed("Hello", ReplyKind::Reply), "Re: Hello");
    assert_eq!(prefixed("  Re: Hello  ", ReplyKind::Reply), "Re: Hello");
    assert_eq!(prefixed("RE: Hello", ReplyKind::ReplyAll), "RE: Hello");
    assert_eq!(prefixed("Hello", ReplyKind::Forward), "Fwd: Hello");
    assert_eq!(prefixed("Fwd: Hello", ReplyKind::Forward), "Fwd: Hello");
    assert_eq!(prefixed("FW: Hello", ReplyKind::Forward), "FW: Hello");
    assert_eq!(prefixed("Re: Hello", ReplyKind::Forward), "Fwd: Re: Hello");
    assert_eq!(prefixed("Fwd: Hello", ReplyKind::Reply), "Re: Fwd: Hello");
}

#[test]
fn reply_prefers_reply_to_handles_self_sent_and_builds_threading_headers() {
    let mine = vec![
        addr(Some("Chris Primary"), "me@example.com"),
        addr(Some("Chris Work"), "work@custom.example"),
    ];
    let original = Original {
        message_id: Some("<msg-2@example.com>".to_string()),
        references: vec![
            "<msg-0@example.com>".to_string(),
            "<msg-1@example.com>".to_string(),
            "<msg-2@example.com>".to_string(),
        ],
        from: Some(addr(Some("Ada"), "ada@example.com")),
        reply_to: vec![addr(Some("Ada Replies"), "ada+reply@example.com")],
        to: vec![addr(None, "WORK@custom.example")],
        cc: vec![addr(Some("Grace"), "grace@example.com")],
        delivered_to: vec![addr(None, "me@example.com")],
        subject: "Re: Design doc".to_string(),
        date_ms: 1_700_000_000_000,
        text: "Line 1\r\n\r\nLine 2  \r\n".to_string(),
        attachments: Vec::new(),
    };

    let plan = plan_reply_with_date(ReplyKind::Reply, &original, &mine, "Nov 14, 2023, 10:13 PM");
    assert_eq!(
        plan.from,
        Some(addr(Some("Chris Work"), "work@custom.example"))
    );
    assert_eq!(
        plan.to,
        vec![addr(Some("Ada Replies"), "ada+reply@example.com")]
    );
    assert!(plan.cc.is_empty());
    assert_eq!(plan.subject, "Re: Design doc");
    assert_eq!(plan.in_reply_to.as_deref(), Some("<msg-2@example.com>"));
    assert_eq!(
        plan.references,
        Some(vec![
            "<msg-0@example.com>".to_string(),
            "<msg-1@example.com>".to_string(),
            "<msg-2@example.com>".to_string(),
        ])
    );
    assert_eq!(
        plan.body,
        "\n\nOn Nov 14, 2023, 10:13 PM, Ada <ada@example.com> wrote:\n> Line 1\n>\n> Line 2"
    );

    // Replying to own sent message sends to original To recipients and selects matching Identity.
    let self_sent = Original {
        message_id: Some("<sent-1@custom.example>".to_string()),
        references: vec![],
        from: Some(addr(None, "work@custom.example")),
        reply_to: vec![],
        to: vec![addr(Some("Bob"), "bob@example.com")],
        cc: vec![],
        delivered_to: vec![],
        subject: "Follow up".to_string(),
        date_ms: 1_700_000_000_000,
        text: "Ping".to_string(),
        attachments: Vec::new(),
    };
    let self_plan = plan_reply_with_date(
        ReplyKind::Reply,
        &self_sent,
        &mine,
        "Nov 14, 2023, 10:13 PM",
    );
    assert_eq!(
        self_plan.from,
        Some(addr(Some("Chris Work"), "work@custom.example"))
    );
    assert_eq!(self_plan.to, vec![addr(Some("Bob"), "bob@example.com")]);
    assert_eq!(self_plan.subject, "Re: Follow up");
    assert_eq!(
        self_plan.references,
        Some(vec!["<sent-1@custom.example>".to_string()])
    );
}

#[test]
fn reply_all_excludes_all_owned_identities_and_deduplicates_to_and_cc() {
    let mine = vec![
        addr(Some("Chris"), "me@example.com"),
        addr(Some("Chris Alias"), "alias@example.com"),
    ];
    let original = Original {
        message_id: Some("<m10@example.com>".to_string()),
        references: vec!["<m9@example.com>".to_string()],
        from: Some(addr(Some("Ada"), "ada@example.com")),
        reply_to: vec![],
        to: vec![
            addr(None, "ME@example.com"),
            addr(Some("Bob"), "bob@example.com"),
            addr(Some("Ada Dup"), "ADA@example.com"),
        ],
        cc: vec![
            addr(None, "alias@example.com"),
            addr(Some("Bob Dup"), "BOB@example.com"),
            addr(Some("Carol"), "carol@example.com"),
            addr(Some("Carol 2"), "carol@example.com"),
        ],
        delivered_to: vec![],
        subject: "Roadmap".to_string(),
        date_ms: 1_700_000_000_000,
        text: "Thoughts?".to_string(),
        attachments: Vec::new(),
    };

    let plan = plan_reply_with_date(
        ReplyKind::ReplyAll,
        &original,
        &mine,
        "Nov 14, 2023, 10:13 PM",
    );
    assert_eq!(plan.from, Some(addr(Some("Chris"), "me@example.com")));
    assert_eq!(
        plan.to,
        vec![
            addr(Some("Ada"), "ada@example.com"),
            addr(Some("Bob"), "bob@example.com"),
        ]
    );
    assert_eq!(plan.cc, vec![addr(Some("Carol"), "carol@example.com")]);
    assert_eq!(plan.subject, "Re: Roadmap");
    assert_eq!(plan.in_reply_to.as_deref(), Some("<m10@example.com>"));
    assert_eq!(
        plan.references,
        Some(vec![
            "<m9@example.com>".to_string(),
            "<m10@example.com>".to_string(),
        ])
    );
}

#[test]
fn forward_clears_recipients_builds_forwarded_block_and_keeps_attachments() {
    let mine = vec![
        addr(Some("Chris"), "me@example.com"),
        addr(Some("Chris Sec"), "sec@example.com"),
    ];
    let att = AttachmentPayload {
        filename: "spec.pdf".to_string(),
        content_type: "application/pdf".to_string(),
        content_base64: "JVBERg==".to_string(),
        ..Default::default()
    };
    let original = Original {
        message_id: Some("<fwd-1@example.com>".to_string()),
        references: vec!["<root@example.com>".to_string()],
        from: Some(addr(Some("Ada"), "ada@example.com")),
        reply_to: vec![],
        to: vec![addr(None, "list@example.com")],
        cc: vec![addr(Some("Grace"), "grace@example.com")],
        delivered_to: vec![addr(None, "sec@example.com")],
        subject: "Fw: Spec".to_string(),
        date_ms: 1_700_000_000_000,
        text: "See attached.\n".to_string(),
        attachments: vec![att.clone()],
    };

    let plan = plan_reply_with_date(
        ReplyKind::Forward,
        &original,
        &mine,
        "Nov 14, 2023, 10:13 PM",
    );
    assert!(plan.to.is_empty());
    assert!(plan.cc.is_empty());
    assert!(plan.bcc.is_empty());
    assert_eq!(plan.from, Some(addr(Some("Chris Sec"), "sec@example.com")));
    assert_eq!(plan.subject, "Fw: Spec");
    assert!(plan.in_reply_to.is_none());
    assert!(plan.references.is_none());
    assert_eq!(plan.attachments, vec![att]);
    assert_eq!(
        plan.body,
        "\n\n---------- Forwarded message ---------\nFrom: Ada <ada@example.com>\nDate: Nov 14, 2023, 10:13 PM\nSubject: Fw: Spec\nTo: list@example.com\nCc: Grace <grace@example.com>\n\nSee attached."
    );
}

#[test]
fn select_identity_checks_to_cc_then_delivered_to_and_caps_references_at_20() {
    let mine = vec![
        addr(Some("Primary"), "primary@example.com"),
        addr(Some("Secondary"), "secondary@example.com"),
    ];
    let delivered_case = Original {
        to: vec![addr(None, "list@example.com")],
        cc: vec![],
        delivered_to: vec![addr(None, "SECONDARY@example.com")],
        ..Original::default()
    };
    assert_eq!(
        select_identity(&delivered_case, &mine),
        Some(addr(Some("Secondary"), "secondary@example.com"))
    );

    // When To matches secondary and Delivered-To matches primary (alias forwarding), To wins.
    let alias_forwarded = Original {
        to: vec![addr(None, "secondary@example.com")],
        delivered_to: vec![addr(None, "primary@example.com")],
        ..Original::default()
    };
    assert_eq!(
        select_identity(&alias_forwarded, &mine),
        Some(addr(Some("Secondary"), "secondary@example.com"))
    );

    // References list is capped at the last 20 entries.
    let refs: Vec<String> = (1..=25).map(|i| format!("<r{i}@example.com>")).collect();
    let long_chain = Original {
        message_id: Some("<r26@example.com>".to_string()),
        references: refs,
        from: Some(addr(None, "ada@example.com")),
        ..Original::default()
    };
    let plan = plan_reply_with_date(
        ReplyKind::Reply,
        &long_chain,
        &mine,
        "Nov 14, 2023, 10:13 PM",
    );
    let out_refs = plan.references.unwrap();
    assert_eq!(out_refs.len(), 20);
    assert_eq!(
        out_refs.first().map(String::as_str),
        Some("<r7@example.com>")
    );
    assert_eq!(
        out_refs.last().map(String::as_str),
        Some("<r26@example.com>")
    );
}

#[test]
fn parses_original_headers_and_merges_with_store_and_persists_account_identities() {
    let raw = concat!(
        "From: Ada Lovelace <ada@example.com>\r\n",
        "Reply-To: Ada Replies <replies@example.com>\r\n",
        "To: Team <team@example.com>\r\n",
        "Cc: Grace Hopper <grace@example.com>\r\n",
        "Delivered-To: work@custom.example\r\n",
        "Subject: Quarterly Plan\r\n",
        "Message-ID: <qplan-2@example.com>\r\n",
        "In-Reply-To: <qplan-1@example.com>\r\n",
        "References: <qplan-0@example.com> <qplan-1@example.com>\r\n",
        "Date: Tue, 14 Nov 2023 22:13:20 +0000\r\n",
        "MIME-Version: 1.0\r\n",
        "Content-Type: multipart/mixed; boundary=\"mix\"\r\n",
        "\r\n",
        "--mix\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "\r\n",
        "Please review.\r\n",
        "--mix\r\n",
        "Content-Type: text/plain; name=\"notes.txt\"\r\n",
        "Content-Disposition: attachment; filename=\"notes.txt\"\r\n",
        "\r\n",
        "hello\r\n",
        "--mix--\r\n"
    );

    let parsed_no_att = parse_original_from_raw(raw.as_bytes(), false).expect("parsed original");
    assert_eq!(
        parsed_no_att.message_id.as_deref(),
        Some("<qplan-2@example.com>")
    );
    assert_eq!(
        parsed_no_att.references,
        vec![
            "<qplan-0@example.com>".to_string(),
            "<qplan-1@example.com>".to_string()
        ]
    );
    assert_eq!(
        parsed_no_att.reply_to,
        vec![addr(Some("Ada Replies"), "replies@example.com")]
    );
    assert_eq!(
        parsed_no_att.cc,
        vec![addr(Some("Grace Hopper"), "grace@example.com")]
    );
    assert_eq!(
        parsed_no_att.delivered_to,
        vec![addr(None, "work@custom.example")]
    );
    assert!(parsed_no_att.attachments.is_empty());

    let parsed_with_att = parse_original_from_raw(raw.as_bytes(), true).expect("parsed with att");
    assert_eq!(parsed_with_att.attachments.len(), 1);
    assert_eq!(parsed_with_att.attachments[0].filename, "notes.txt");

    let dir = std::env::temp_dir().join(format!("normie-reply-store-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    store
        .upsert_account("gmail:me@example.com", AccountKind::Gmail, "me@example.com")
        .unwrap();
    store
        .set_mailboxes(
            "gmail:me@example.com",
            &[normie_core::domain::Mailbox {
                path: "INBOX".to_string(),
                role: Some(normie_core::domain::MailboxRole::Inbox),
            }],
        )
        .unwrap();
    store
        .apply_changes(
            "gmail:me@example.com",
            "INBOX",
            &ApplyChangesBatch {
                state: Some(normie_core::domain::SyncState {
                    uid_validity: "1".to_string(),
                    uid_next: 2,
                    highest_modseq: None,
                }),
                reset: true,
                headers: vec![normie_core::domain::RemoteHeader {
                    uid: 1,
                    remote_id: "r1".to_string(),
                    thread_id: Some("th-1".to_string()),
                    message_id: Some("<qplan-2@example.com>".to_string()),
                    in_reply_to: Some("<qplan-1@example.com>".to_string()),
                    references: Some(vec!["<qplan-0@example.com>".to_string()]),
                    subject: "Quarterly Plan".to_string(),
                    from: Some(addr(Some("Ada Lovelace"), "ada@example.com")),
                    to: vec![addr(Some("Team"), "team@example.com")],
                    date: 1_700_000_000_000,
                    flags: vec![],
                    labels: vec!["\\Inbox".to_string()],
                    is_list: Some(false),
                }],
                flag_changes: vec![],
                vanished: vec![],
            },
            1_700_000_000_000,
        )
        .unwrap();
    store
        .put_bodies(
            "gmail:me@example.com",
            "INBOX",
            &[BodyInput {
                uid: 1,
                raw: raw.as_bytes().to_vec(),
                text: "Please review.".to_string(),
            }],
        )
        .unwrap();

    let original = store
        .latest_thread_original("gmail:me@example.com", "th-1", false)
        .unwrap()
        .expect("thread original");
    assert_eq!(
        original.delivered_to,
        vec![addr(None, "work@custom.example")]
    );
    assert_eq!(
        original.reply_to,
        vec![addr(Some("Ada Replies"), "replies@example.com")]
    );
    assert_eq!(
        original.cc,
        vec![addr(Some("Grace Hopper"), "grace@example.com")]
    );

    let accounts_path = dir.join("accounts.json");
    write_accounts_file(
        &accounts_path,
        &[AccountRecord {
            id: "gmail:me@example.com".to_string(),
            kind: AccountKind::Gmail,
            email: "me@example.com".to_string(),
            status: ElectronAccountStatus::Ok,
            identities: Some(vec![AccountIdentityRecord {
                name: Some("Old".to_string()),
                address: "me@example.com".to_string(),
            }]),
            settings: Some(serde_json::json!({"customField": 42})),
        }],
    )
    .unwrap();

    let updated_acct = Account {
        id: "gmail:me@example.com".to_string(),
        kind: AccountKind::Gmail,
        email: "me@example.com".to_string(),
        status: AccountStatus::Connected,
        identities: vec![
            Identity {
                account_id: "gmail:me@example.com".to_string(),
                address: "work@custom.example".to_string(),
                name: Some("Chris Work".to_string()),
            },
            Identity {
                account_id: "gmail:me@example.com".to_string(),
                address: "me@example.com".to_string(),
                name: Some("Chris".to_string()),
            },
        ],
    };
    save_account_identities(&accounts_path, &updated_acct).unwrap();

    let reloaded = read_accounts_file(&accounts_path).unwrap();
    assert_eq!(reloaded.len(), 1);
    assert_eq!(
        reloaded[0].settings,
        Some(serde_json::json!({"customField": 42}))
    );
    assert_eq!(
        reloaded[0].identities.as_deref(),
        Some(
            [
                AccountIdentityRecord {
                    name: Some("Chris Work".to_string()),
                    address: "work@custom.example".to_string(),
                },
                AccountIdentityRecord {
                    name: Some("Chris".to_string()),
                    address: "me@example.com".to_string(),
                },
            ]
            .as_slice()
        )
    );

    let _ = std::fs::remove_dir_all(&dir);
}
