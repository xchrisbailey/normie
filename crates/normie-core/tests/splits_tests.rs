use normie_core::domain::{
    Account, AccountKind, AccountStatus, RowTags, ThreadRow, thread_row_key,
};
use normie_core::splits::{
    SplitAccount, SplitDef, SplitEntry, StringOrList, account_summaries, built_in_splits,
    default_split_entries, filter_rows_by_account, is_list_mail, load_splits_file,
    parse_splits_value, save_splits_atomic, split_counts, split_summaries, split_tabs,
    tabs_that_fit,
};
use serde_json::json;

fn row(key: &str, account_id: &str, unread: bool, tags: RowTags) -> ThreadRow {
    ThreadRow {
        key: thread_row_key(account_id, key),
        account_id: account_id.to_string(),
        thread_key: key.to_string(),
        subject: key.to_string(),
        from: tags.sender.clone().unwrap_or_else(|| "Someone".to_string()),
        date: 1_700_000_000_000,
        snippet: String::new(),
        unread,
        starred: false,
        count: 1,
        tags,
    }
}

fn matching_split_ids(splits: &[SplitDef], r: &ThreadRow) -> Vec<String> {
    splits
        .iter()
        .filter(|s| s.matches(r))
        .map(|s| s.id.clone())
        .collect()
}

#[test]
fn built_in_splits_classify_threads_and_support_multi_split_membership() {
    let splits = built_in_splits(&[]);

    let known_person = row(
        "t-ada",
        "gmail:me@example.com",
        true,
        RowTags {
            known: true,
            sender: Some("ada@example.com".to_string()),
            ..RowTags::default()
        },
    );
    let newsletter = row(
        "t-news",
        "gmail:me@example.com",
        true,
        RowTags {
            newsletter: true,
            sender: Some("news@example.com".to_string()),
            ..RowTags::default()
        },
    );
    let stranger = row(
        "t-stranger",
        "gmail:me@example.com",
        false,
        RowTags {
            sender: Some("stranger@example.com".to_string()),
            ..RowTags::default()
        },
    );
    let vip_newsletter = row(
        "t-boss-news",
        "gmail:me@example.com",
        true,
        RowTags {
            newsletter: true,
            vip: true,
            sender: Some("boss@example.com".to_string()),
            ..RowTags::default()
        },
    );
    let vip_direct = row(
        "t-boss-direct",
        "gmail:me@example.com",
        false,
        RowTags {
            vip: true,
            sender: Some("boss@example.com".to_string()),
            ..RowTags::default()
        },
    );
    let snoozed = row(
        "t-snoozed",
        "gmail:me@example.com",
        true,
        RowTags {
            known: true,
            vip: true,
            snoozed_until: Some(1_700_100_000_000),
            sender: Some("ada@example.com".to_string()),
            ..RowTags::default()
        },
    );

    assert_eq!(
        matching_split_ids(&splits, &known_person),
        vec!["inbox", "important"]
    );
    assert_eq!(
        matching_split_ids(&splits, &newsletter),
        vec!["inbox", "newsletters"]
    );
    assert_eq!(
        matching_split_ids(&splits, &stranger),
        vec!["inbox", "other"]
    );
    assert_eq!(
        matching_split_ids(&splits, &vip_newsletter),
        vec!["inbox", "newsletters", "vip"]
    );
    assert_eq!(
        matching_split_ids(&splits, &vip_direct),
        vec!["inbox", "important", "vip"]
    );
    // Snoozed Threads appear only in Snoozed and are excluded from all other Splits.
    assert_eq!(matching_split_ids(&splits, &snoozed), vec!["snoozed"]);
}

#[test]
fn built_in_splits_add_per_account_tabs_when_multiple_accounts_exist_and_compute_summaries() {
    let accounts = vec![
        SplitAccount {
            id: "gmail:work@acme.com".to_string(),
            name: "work@acme.com".to_string(),
        },
        SplitAccount {
            id: "icloud:home".to_string(),
            name: "me@icloud.com".to_string(),
        },
    ];
    let splits = built_in_splits(&accounts);
    let names: Vec<&str> = splits.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "Inbox",
            "Important",
            "Other",
            "Newsletters",
            "VIP",
            "work@acme.com",
            "me@icloud.com",
            "Snoozed",
        ]
    );

    let rows = vec![
        row(
            "t1",
            "gmail:work@acme.com",
            true,
            RowTags {
                known: true,
                sender: Some("ada@acme.com".to_string()),
                ..RowTags::default()
            },
        ),
        row(
            "t2",
            "gmail:work@acme.com",
            false,
            RowTags {
                newsletter: true,
                sender: Some("digest@acme.com".to_string()),
                ..RowTags::default()
            },
        ),
        row(
            "t3",
            "icloud:home",
            true,
            RowTags {
                vip: true,
                newsletter: true,
                sender: Some("vip@home.org".to_string()),
                ..RowTags::default()
            },
        ),
        row(
            "t4",
            "icloud:home",
            true,
            RowTags {
                snoozed_until: Some(1_700_050_000_000),
                ..RowTags::default()
            },
        ),
    ];

    let counts = split_counts(&splits, &rows);
    assert_eq!(counts.get("inbox"), Some(&3));
    assert_eq!(counts.get("important"), Some(&1));
    assert_eq!(counts.get("newsletters"), Some(&2));
    assert_eq!(counts.get("vip"), Some(&1));
    assert_eq!(counts.get("account:gmail:work@acme.com"), Some(&2));
    assert_eq!(counts.get("account:icloud:home"), Some(&1));
    assert_eq!(counts.get("snoozed"), Some(&1));

    let summaries = split_summaries(&splits, &rows, 1);
    let news = summaries.get("newsletters").unwrap();
    assert_eq!(news.count, 2);
    assert!(news.unread);
    assert_eq!(news.unread_count, 1);
    assert_eq!(news.newest.len(), 1);
    assert_eq!(news.newest[0].thread_key, "t2");
}

#[test]
fn detects_newsletter_list_headers() {
    assert!(is_list_mail("List-Unsubscribe: <mailto:x@y>\r\n"));
    assert!(is_list_mail(
        "Subject: x\r\nList-Id: Foo <foo.example.com>\r\n"
    ));
    assert!(is_list_mail("Precedence: bulk\r\n"));
    assert!(is_list_mail("Precedence:\r\n list\r\n"));
    assert!(!is_list_mail("Precedence: first-class\r\nSubject: hi\r\n"));
    assert!(!is_list_mail(""));
}

#[test]
fn splits_json_orders_renames_hides_and_evaluates_custom_rules() {
    let accounts = vec![
        SplitAccount {
            id: "gmail:work@acme.com".to_string(),
            name: "work@acme.com".to_string(),
        },
        SplitAccount {
            id: "icloud:me".to_string(),
            name: "me@icloud.com".to_string(),
        },
    ];

    // Missing file -> built-ins with empty problems.
    let missing = parse_splits_value(None, &accounts);
    assert!(missing.problems.is_empty());
    let ids: Vec<&str> = missing.splits.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "inbox",
            "important",
            "other",
            "newsletters",
            "vip",
            "account:gmail:work@acme.com",
            "account:icloud:me",
            "snoozed",
        ]
    );
    let notifying: Vec<&str> = missing
        .splits
        .iter()
        .filter(|s| s.notify)
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(notifying, vec!["important"]);

    // Order, rename, hide built-ins, expand "accounts", always start with Inbox and end with Snoozed.
    let custom_order = json!([
        { "id": "newsletters", "name": "Reading" },
        { "id": "accounts" },
        { "id": "important", "notify": false }
    ]);
    let ordered = parse_splits_value(Some(&custom_order), &accounts);
    assert!(ordered.problems.is_empty());
    let names: Vec<&str> = ordered.splits.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "Inbox",
            "Reading",
            "work@acme.com",
            "me@icloud.com",
            "Important",
            "Snoozed",
        ]
    );
    assert!(!ordered.splits.iter().any(|s| s.notify));

    // Custom rules: from (@domain & exact), account, label, newsletter, vip, notify.
    let custom_rules = json!([
        {
            "id": "acme",
            "name": "Acme",
            "from": ["@acme.com", "boss@elsewhere.com"],
            "newsletter": false,
            "notify": true
        },
        { "id": "home", "name": "Home", "account": "me@icloud.com" },
        { "id": "clients", "name": "Clients", "label": "Clients" },
        { "id": "vips", "name": "VIP lists", "vip": true, "newsletter": true }
    ]);
    let parsed = parse_splits_value(Some(&custom_rules), &accounts);
    assert!(
        parsed.problems.is_empty(),
        "problems: {:?}",
        parsed.problems
    );
    let by_id = |id: &str| parsed.splits.iter().find(|s| s.id == id).unwrap();

    assert!(by_id("acme").matches(&row(
        "r1",
        "gmail:work@acme.com",
        false,
        RowTags {
            sender: Some("ana@acme.com".to_string()),
            ..RowTags::default()
        }
    )));
    assert!(by_id("acme").matches(&row(
        "r2",
        "gmail:work@acme.com",
        false,
        RowTags {
            sender: Some("boss@elsewhere.com".to_string()),
            ..RowTags::default()
        }
    )));
    assert!(!by_id("acme").matches(&row(
        "r3",
        "gmail:work@acme.com",
        false,
        RowTags {
            sender: Some("ana@acme.com".to_string()),
            newsletter: true,
            ..RowTags::default()
        }
    )));
    assert!(!by_id("acme").matches(&row(
        "r4",
        "gmail:work@acme.com",
        false,
        RowTags {
            sender: Some("x@notacme.com".to_string()),
            ..RowTags::default()
        }
    )));
    assert!(by_id("acme").notify);

    assert!(by_id("home").matches(&row("r5", "icloud:me", false, RowTags::default())));
    assert!(!by_id("home").matches(&row("r6", "gmail:work@acme.com", false, RowTags::default())));

    assert!(by_id("clients").matches(&row(
        "r7",
        "gmail:work@acme.com",
        false,
        RowTags {
            labels: vec!["clients".to_string()],
            ..RowTags::default()
        }
    )));

    assert!(by_id("vips").matches(&row(
        "r8",
        "gmail:work@acme.com",
        false,
        RowTags {
            vip: true,
            newsletter: true,
            ..RowTags::default()
        }
    )));
    assert!(!by_id("vips").matches(&row(
        "r9",
        "gmail:work@acme.com",
        false,
        RowTags {
            vip: true,
            newsletter: false,
            ..RowTags::default()
        }
    )));
}

#[test]
fn splits_json_reports_problems_and_skips_invalid_entries() {
    let accounts = vec![SplitAccount {
        id: "gmail:work@acme.com".to_string(),
        name: "work@acme.com".to_string(),
    }];
    let bad = json!([
        { "id": "Bad Id" },
        { "id": "nameless", "from": "@x.com" },
        { "id": "vip", "from": "@x.com" },
        { "id": "vip" },
        { "id": "who", "name": "Who", "account": "nobody@nowhere" },
        { "id": "odd", "name": "Odd", "colour": "red" },
        "nope"
    ]);
    let res = parse_splits_value(Some(&bad), &accounts);
    assert_eq!(res.problems.len(), 6, "problems: {:?}", res.problems);
    let ids: Vec<&str> = res.splits.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["inbox", "vip", "odd", "snoozed"]);

    let dup = parse_splits_value(Some(&json!([{ "id": "vip" }, { "id": "vip" }])), &accounts);
    assert_eq!(
        dup.problems,
        vec!["\"vip\" is listed twice; the first one is kept."]
    );

    let non_list = parse_splits_value(Some(&json!({ "not": "a list" })), &accounts);
    assert_eq!(non_list.problems.len(), 1);
}

#[test]
fn splits_json_roundtrips_atomically_and_computes_account_summaries() {
    let dir = std::env::temp_dir().join(format!("normie-splits-io-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("splits.json");

    let accounts = vec![
        Account {
            id: "gmail:work@acme.com".to_string(),
            kind: AccountKind::Gmail,
            email: "work@acme.com".to_string(),
            status: AccountStatus::Connected,
            identities: Vec::new(),
        },
        Account {
            id: "icloud:home".to_string(),
            kind: AccountKind::Imap,
            email: "me@icloud.com".to_string(),
            status: AccountStatus::Connected,
            identities: Vec::new(),
        },
    ];
    let split_accts: Vec<SplitAccount> = accounts.iter().map(SplitAccount::from).collect();

    let mut entries = default_split_entries(&split_accts);
    entries.push(SplitEntry {
        id: "acme".to_string(),
        name: Some("Acme".to_string()),
        notify: Some(true),
        from: Some(StringOrList::One("@acme.com".to_string())),
        account: Some("work@acme.com".to_string()),
        label: Some(StringOrList::Many(vec!["Projects".to_string()])),
        newsletter: Some(false),
        vip: None,
    });

    save_splits_atomic(&path, &entries).unwrap();
    let loaded = load_splits_file(&path, &split_accts);
    assert!(
        loaded.problems.is_empty(),
        "problems: {:?}",
        loaded.problems
    );
    assert!(loaded.splits.iter().any(|s| s.id == "acme"));
    assert_eq!(loaded.entries.last().map(|e| e.id.as_str()), Some("acme"));

    let rows = vec![
        row("a", "gmail:work@acme.com", true, RowTags::default()),
        row("b", "gmail:work@acme.com", false, RowTags::default()),
        row("c", "icloud:home", true, RowTags::default()),
    ];
    let acct_sums = account_summaries(&accounts, &rows);
    assert_eq!(acct_sums.len(), 2);
    assert_eq!(acct_sums[0].count, 2);
    assert_eq!(acct_sums[0].unread_count, 1);
    assert_eq!(acct_sums[1].count, 1);
    assert_eq!(acct_sums[1].unread_count, 1);

    let filtered = filter_rows_by_account(&rows, Some("icloud:home"));
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].thread_key, "c");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tab_fit_shows_tabs_that_fit_reserving_more_room_and_always_keeps_open_split_visible() {
    assert_eq!(tabs_that_fit(&[80.0, 80.0, 80.0], 244.0, 40.0, 2.0), 3);
    assert_eq!(tabs_that_fit(&[80.0, 80.0, 80.0], 243.0, 40.0, 2.0), 2);
    assert_eq!(tabs_that_fit(&[80.0, 80.0, 80.0], 120.0, 40.0, 2.0), 0);

    let splits: Vec<SplitDef> = ["inbox", "important", "other", "newsletters", "snoozed"]
        .into_iter()
        .map(|id| SplitDef {
            id: id.to_string(),
            name: id.to_string(),
            notify: false,
            kind: normie_core::splits::SplitKind::BuiltInInbox,
        })
        .collect();

    let (shown1, more1) = split_tabs(&splits, 3, "important");
    let shown_ids1: Vec<&str> = shown1.iter().map(|s| s.id.as_str()).collect();
    let more_ids1: Vec<&str> = more1.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(shown_ids1, vec!["inbox", "important", "other"]);
    assert_eq!(more_ids1, vec!["newsletters", "snoozed"]);

    let (shown2, more2) = split_tabs(&splits, 3, "snoozed");
    let shown_ids2: Vec<&str> = shown2.iter().map(|s| s.id.as_str()).collect();
    let more_ids2: Vec<&str> = more2.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(shown_ids2, vec!["inbox", "important", "snoozed"]);
    assert_eq!(more_ids2, vec!["other", "newsletters"]);

    let (shown3, more3) = split_tabs(&splits, 0, "other");
    let shown_ids3: Vec<&str> = shown3.iter().map(|s| s.id.as_str()).collect();
    let more_ids3: Vec<&str> = more3.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(shown_ids3, vec!["other"]);
    assert_eq!(
        more_ids3,
        vec!["inbox", "important", "newsletters", "snoozed"]
    );
}
