use normie_core::snippets::{
    Snippet, expand_at, filter_snippets, find_snippet, insert_at, is_valid_trigger,
    load_snippets_file, parse_snippets_str, save_snippets_atomic,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-snippets-test-{name}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parses_snippets_json_objects_and_reports_invalid_entries() {
    let raw = r#"{
        "thanks": "Thanks so much!",
        "sig": { "name": "Signature", "text": "Chris\nSent from Normie" },
        "emptyName": { "name": "", "text": "Fallback name" },
        "bad trigger!": "ignored",
        "badValue": 42
    }"#;
    let parsed = parse_snippets_str(raw);
    assert_eq!(parsed.problems.len(), 2);
    assert_eq!(parsed.snippets.len(), 3);

    let thanks = find_snippet(&parsed.snippets, "THANKS").expect("case-insensitive trigger");
    assert_eq!(thanks.name, "thanks");
    assert_eq!(thanks.text, "Thanks so much!");

    let sig = find_snippet(&parsed.snippets, "Signature").expect("find by name");
    assert_eq!(sig.trigger, "sig");
    assert_eq!(sig.text, "Chris\nSent from Normie");

    let fallback = find_snippet(&parsed.snippets, "emptyName").unwrap();
    assert_eq!(fallback.name, "emptyName");

    let non_obj = parse_snippets_str("[]");
    assert!(non_obj.snippets.is_empty());
    assert_eq!(non_obj.problems.len(), 1);

    assert!(is_valid_trigger("follow-up_1"));
    assert!(!is_valid_trigger("-bad"));
    assert!(!is_valid_trigger("has space"));
}

#[test]
fn expands_semicolon_trigger_at_cursor_boundaries_and_inserts_text() {
    let snippets = vec![
        Snippet {
            trigger: "thanks".to_string(),
            name: "Thanks".to_string(),
            text: "Thanks so much!".to_string(),
        },
        Snippet {
            trigger: "sig".to_string(),
            name: "Signature".to_string(),
            text: "— Chris".to_string(),
        },
    ];

    // At start of text
    let e1 = expand_at(";thanks", ";thanks".len(), &snippets).expect("start of string");
    assert_eq!(e1.text, "Thanks so much!");
    assert_eq!(e1.cursor, "Thanks so much!".len());

    // After whitespace or '(' with trailing text preserved
    let body = "Great work. (;Thanks) later";
    let cursor = "Great work. (;Thanks".len();
    let e2 = expand_at(body, cursor, &snippets).expect("after paren, case-insensitive");
    assert_eq!(e2.text, "Great work. (Thanks so much!) later");
    assert_eq!(e2.cursor, "Great work. (Thanks so much!".len());

    // Mid-word must NOT expand
    assert!(expand_at("foo;thanks", "foo;thanks".len(), &snippets).is_none());

    // Unknown trigger returns None
    assert!(expand_at(";unknown", ";unknown".len(), &snippets).is_none());

    // insert_at replaces selection and moves caret after inserted text
    let ins = insert_at("Hello world", 6, 11, "— Chris");
    assert_eq!(ins.text, "Hello — Chris");
    assert_eq!(ins.cursor, "Hello — Chris".len());

    // filter_snippets matches trigger, name, and body
    let filtered = filter_snippets(&snippets, "sign");
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].trigger, "sig");
}

#[test]
fn loads_and_saves_snippets_atomically() {
    let tmp = TempDir::new("io");
    let path = tmp.0.join("snippets.json");

    // Missing file returns empty without problems
    let missing = load_snippets_file(&path);
    assert!(missing.snippets.is_empty());
    assert!(missing.problems.is_empty());

    let snippets = vec![
        Snippet {
            trigger: "thanks".to_string(),
            name: "thanks".to_string(),
            text: "Thanks so much!".to_string(),
        },
        Snippet {
            trigger: "sig".to_string(),
            name: "Signature".to_string(),
            text: "Chris\nSent from Normie".to_string(),
        },
    ];
    save_snippets_atomic(&path, &snippets).unwrap();

    // Verify clean Electron-compatible JSON format (bare string when name == trigger)
    let raw = std::fs::read_to_string(&path).unwrap();
    let val: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(val["thanks"], "Thanks so much!");
    assert_eq!(val["sig"]["name"], "Signature");
    assert_eq!(val["sig"]["text"], "Chris\nSent from Normie");

    let reloaded = load_snippets_file(&path);
    assert!(reloaded.problems.is_empty());
    assert_eq!(reloaded.snippets.len(), 2);
}
