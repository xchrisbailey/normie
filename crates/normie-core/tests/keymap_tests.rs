use normie_core::keymap::{
    APP_SECTION, Context, DEFAULT_ACTIONS, KeyResolver, Resolution, action_items, fuzzy_score,
    help_sections, key_label, load_keymap_or_default, menu_sections, merge_keymap, normalize_key,
    normalize_token, rank_items,
};
use serde_json::json;

#[test]
fn normalizes_tokens_and_merges_keymap_overrides_with_collision_checks() {
    assert_eq!(
        normalize_token("cmd-shift-d").as_deref(),
        Some("Cmd-Shift-D")
    );
    assert_eq!(normalize_token("shift-h").as_deref(), Some("Shift-H"));
    assert_eq!(normalize_token("command-k").as_deref(), Some("Cmd-K"));
    assert_eq!(normalize_token("shift-#").as_deref(), Some("#"));
    assert_eq!(normalize_token("-").as_deref(), Some("-"));
    assert_eq!(normalize_token("Cmd--").as_deref(), Some("Cmd--"));
    assert_eq!(normalize_token("bad-mod-a"), None);
    assert_eq!(normalize_key("  g   i  ").as_deref(), Some("g i"));

    assert!(
        DEFAULT_ACTIONS
            .iter()
            .any(|a| a.id == "thread.done" && a.contexts.contains(&Context::List))
    );
    assert!(
        DEFAULT_ACTIONS
            .iter()
            .any(|a| a.id == "palette.open" && a.default_keys == ["Cmd-K"])
    );
    assert!(
        DEFAULT_ACTIONS
            .iter()
            .any(|a| a.id == "help.keys" && a.default_keys == ["?"])
    );

    // Valid override + unbind + collision with default + unknown action.
    let overrides = json!({
        "thread.done": "d",
        "thread.star": [],
        "list.down": "e",
        "no.such.action": "x"
    });
    let merged = merge_keymap(DEFAULT_ACTIONS, Some(&overrides));

    let done = merged
        .actions
        .iter()
        .find(|a| a.id == "thread.done")
        .unwrap();
    assert_eq!(done.keys, vec!["d"]);

    let star = merged
        .actions
        .iter()
        .find(|a| a.id == "thread.star")
        .unwrap();
    assert!(star.keys.is_empty());

    let down = merged.actions.iter().find(|a| a.id == "list.down").unwrap();
    assert_eq!(down.keys, vec!["e"]);

    // Unknown action reported as a problem, never fatal.
    assert!(merged.problems.iter().any(|p| p.contains("no.such.action")));

    // Default "e" was on thread.done, which was rebound to "d", so no lost default for thread.done,
    // while "d" didn't collide with anything else. Let's also test stealing a default key ("r"):
    let steal = json!({
        "thread.done": "r"
    });
    let steal_res = merge_keymap(DEFAULT_ACTIONS, Some(&steal));
    let reply = steal_res
        .actions
        .iter()
        .find(|a| a.id == "compose.reply")
        .unwrap();
    assert!(reply.keys.is_empty());
    assert!(
        steal_res
            .problems
            .iter()
            .any(|p| p.contains("compose.reply") && p.contains("thread.done"))
    );
}

#[test]
fn key_resolver_handles_sequences_timeouts_and_disk_loading() {
    let merged = merge_keymap(DEFAULT_ACTIONS, None);
    let mut resolver = KeyResolver::new(&merged.actions, 1000);

    // Single key resolves immediately.
    assert_eq!(
        resolver.feed("j", Context::List, 100),
        Resolution::Action("list.down".to_string())
    );

    // Sequence "g g" enters pending then resolves.
    assert_eq!(resolver.feed("g", Context::List, 200), Resolution::Pending);
    assert_eq!(
        resolver.feed("g", Context::List, 400),
        Resolution::Action("list.top".to_string())
    );

    // Failed sequence "g x j" falls back to fresh "j" -> list.down.
    assert_eq!(resolver.feed("g", Context::List, 500), Resolution::Pending);
    assert_eq!(
        resolver.feed("j", Context::List, 600),
        Resolution::Action("list.down".to_string())
    );

    // Sequence timeout discards stale prefix ("i" alone is unbound in List, bound in Reader).
    assert_eq!(resolver.feed("g", Context::List, 1000), Resolution::Pending);
    assert_eq!(resolver.feed("i", Context::List, 2500), Resolution::None);
    assert_eq!(
        resolver.feed("i", Context::Reader, 2600),
        Resolution::Action("reader.images".to_string())
    );

    // Disk loading: missing, valid JSON, and malformed JSON.
    let tmp = std::env::temp_dir().join(format!("normie-keymap-test-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&tmp);

    let missing = load_keymap_or_default(&tmp);
    assert!(missing.problems.is_empty());

    std::fs::write(&tmp, r#"{"thread.done": "d"}"#).unwrap();
    let loaded = load_keymap_or_default(&tmp);
    assert!(loaded.problems.is_empty());
    assert_eq!(
        loaded
            .actions
            .iter()
            .find(|a| a.id == "thread.done")
            .unwrap()
            .keys,
        vec!["d"]
    );

    std::fs::write(&tmp, r#"{not valid json"#).unwrap();
    let broken = load_keymap_or_default(&tmp);
    assert!(!broken.problems.is_empty());
    assert_eq!(
        broken
            .actions
            .iter()
            .find(|a| a.id == "thread.done")
            .unwrap()
            .keys,
        vec!["e"]
    );
    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn fuzzy_scoring_ranks_word_starts_and_builds_palette_items() {
    // "us" matches "Undo Send" higher than "Focus" because both 'u' and 's' are word starts.
    let undo_send = fuzzy_score("us", "Undo Send").expect("should match");
    let focus = fuzzy_score("us", "Focus").expect("should match");
    assert!(
        undo_send > focus,
        "expected Undo Send ({undo_send}) > Focus ({focus})"
    );
    assert_eq!(fuzzy_score("xyz", "Done"), None);

    // Key glyph formatting matching src/renderer/commands/palette.ts.
    assert_eq!(key_label("Cmd-Shift-D"), "⌘⇧D");
    assert_eq!(key_label("g i"), "G I");
    assert_eq!(key_label("ArrowDown"), "↓");
    assert_eq!(key_label("Escape"), "Esc");

    let merged = merge_keymap(DEFAULT_ACTIONS, Some(&json!({ "thread.done": "d" })));
    let items = action_items(&merged.actions, Context::List);
    let done_item = items.iter().find(|i| i.id == "thread.done").unwrap();
    assert_eq!(done_item.name, "Done");
    assert_eq!(done_item.hint.as_deref(), Some("D"));

    let ranked = rank_items("done", &items, 10);
    assert_eq!(ranked.first().map(|i| i.id.as_str()), Some("thread.done"));
}

#[test]
fn menu_and_help_sections_reflect_custom_keymap_overrides() {
    let merged = merge_keymap(
        DEFAULT_ACTIONS,
        Some(&json!({
            "thread.done": "d",
            "palette.open": "Cmd-P"
        })),
    );

    let menus = menu_sections(&merged.actions);
    let section_names: Vec<&str> = menus.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(
        section_names,
        vec![APP_SECTION, "Go", "Thread", "Message", "View"]
    );

    let view_sec = menus.iter().find(|s| s.label == "View").unwrap();
    let palette_entry = view_sec
        .entries
        .iter()
        .find(|e| e.ids == ["palette.open"])
        .unwrap();
    assert_eq!(palette_entry.key.as_deref(), Some("Cmd-P"));

    // Send Undo uses Cmd-Z which is owned by the standard Edit menu, so it must not claim a menu key equivalent.
    let msg_sec = menus.iter().find(|s| s.label == "Message").unwrap();
    let undo_send = msg_sec
        .entries
        .iter()
        .find(|e| e.ids == ["send.undo"])
        .unwrap();
    assert_eq!(undo_send.key, None);

    // Help sheet reflects rebound "thread.done" -> "D", collapses Show Account 1..9, and includes Composer.
    let help = help_sections(&merged.actions);
    let thread_help = help.iter().find(|s| s.title == "Thread").unwrap();
    let done_row = thread_help.rows.iter().find(|r| r.name == "Done").unwrap();
    assert_eq!(done_row.keys, vec!["D"]);

    let go_help = help.iter().find(|s| s.title == "Go").unwrap();
    assert!(
        go_help
            .rows
            .iter()
            .any(|r| r.name == "Show an Account's Tab" && r.keys == ["1–9"])
    );
    let composer_help = help.last().expect("expected Composer section");
    assert_eq!(composer_help.title, "Composer");
    assert!(
        composer_help
            .rows
            .iter()
            .any(|r| r.name == "Reminder If No Reply")
    );
}
