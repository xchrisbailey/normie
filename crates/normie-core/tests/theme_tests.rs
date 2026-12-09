use normie_core::config::ColorMode;
use normie_core::themes::{
    Rgba8, ThemeChoice, ThemeSource, ThemeStore, ThemeTokens, ThemeType, contrast, parse_theme_file,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempThemeDir(PathBuf);

impl TempThemeDir {
    fn new() -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-theme-test-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempThemeDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parses_vscode_jsonc_theme_with_comments_and_trailing_commas() {
    let raw = r##"{
        // Line comment
        "name": "Custom // Not a comment",
        "type": "vs-dark",
        /* Block
           comment */
        "colors": {
            "editor.background": "#101218",
            "editor.foreground": "#eef1f7",
            "invalid.color": "not-a-hex",
            "ignored.null": null,
        },
    }"##;

    let parsed = parse_theme_file(raw).expect("valid JSONC theme");
    assert_eq!(parsed.name.as_deref(), Some("Custom // Not a comment"));
    assert_eq!(parsed.theme_type, Some(ThemeType::Dark));
    assert_eq!(
        parsed.colors.get("editor.background").map(String::as_str),
        Some("#101218")
    );
    assert!(!parsed.colors.contains_key("invalid.color"));
    assert!(!parsed.colors.contains_key("ignored.null"));
}

#[test]
fn lists_all_bundled_grouped_and_standalone_themes() {
    let store = ThemeStore::new(PathBuf::from("/nonexistent/normie-test-themes"));
    let list = store.list();
    assert!(list.problems.is_empty(), "problems: {:?}", list.problems);

    let paired_ids = [
        "normie",
        "catppuccin",
        "github",
        "gruvbox",
        "kanagawa",
        "rose-pine",
        "solarized",
        "tokyo-night",
    ];
    for id in paired_ids {
        let summary = list
            .themes
            .iter()
            .find(|t| t.id == id)
            .unwrap_or_else(|| panic!("missing bundled group {id}"));
        assert_eq!(summary.source, ThemeSource::Bundled);
        assert!(summary.light.is_some(), "{id} missing light variant");
        assert!(summary.dark.is_some(), "{id} missing dark variant");
    }

    let dracula = list
        .themes
        .iter()
        .find(|t| t.id == "dracula")
        .expect("missing dracula");
    assert!(dracula.light.is_none());
    assert!(dracula.dark.is_some());

    let nord = list
        .themes
        .iter()
        .find(|t| t.id == "nord")
        .expect("missing nord");
    assert!(nord.light.is_none());
    assert!(nord.dark.is_some());

    assert_eq!(list.themes.len(), 12);
}

#[test]
fn user_themes_override_bundled_and_group_custom_pairs() {
    let dir = TempThemeDir::new();

    // Override normie-dark
    std::fs::write(
        dir.0.join("normie-dark.json"),
        r##"{
            "name": "Normie Dark Custom",
            "type": "dark",
            "colors": { "editor.background": "#010203" }
        }"##,
    )
    .unwrap();

    // Custom paired theme (<base>-light + <base>-dark)
    std::fs::write(
        dir.0.join("acme-light.json"),
        r##"{ "name": "Acme Light", "type": "light", "colors": { "editor.background": "#fefefe" } }"##,
    )
    .unwrap();
    std::fs::write(
        dir.0.join("acme-dark.json"),
        r##"{ "name": "Acme Dark", "type": "dark", "colors": { "editor.background": "#121212" } }"##,
    )
    .unwrap();

    // Broken file should be reported in problems without breaking valid themes
    std::fs::write(dir.0.join("broken.json"), "{ not valid json").unwrap();

    let store = ThemeStore::new(&dir.0);
    let list = store.list();
    assert_eq!(list.problems.len(), 1);
    assert!(list.problems[0].contains("broken.json"));

    let normie = list.themes.iter().find(|t| t.id == "normie").unwrap();
    assert_eq!(normie.source, ThemeSource::User);
    assert_eq!(
        normie
            .dark
            .as_ref()
            .unwrap()
            .colors
            .get("editor.background")
            .map(String::as_str),
        Some("#010203")
    );

    let acme = list
        .themes
        .iter()
        .find(|t| t.id == "acme")
        .expect("acme pair");
    assert_eq!(acme.name, "Acme");
    assert_eq!(acme.source, ThemeSource::User);
    assert_eq!(acme.light.as_ref().unwrap().id, "acme-light");
    assert_eq!(acme.dark.as_ref().unwrap().id, "acme-dark");
}

#[test]
fn three_way_color_mode_and_single_look_theme_preserve_saved_mode() {
    let dir = TempThemeDir::new();
    std::fs::write(
        dir.0.join("paper-only.json"),
        r##"{ "name": "Paper Only", "type": "light", "colors": { "editor.background": "#ffffff" } }"##,
    )
    .unwrap();

    let store = ThemeStore::new(&dir.0);

    // Paired theme follows System / Light / Dark
    let sys_dark = store.active(
        &ThemeChoice {
            theme: "catppuccin".to_string(),
            mode: ColorMode::System,
        },
        true,
    );
    assert_eq!(sys_dark.theme.id, "catppuccin-mocha");
    assert_eq!(sys_dark.theme.theme_type, ThemeType::Dark);
    assert_eq!(sys_dark.choice.mode, ColorMode::System);

    let sys_light = store.active(
        &ThemeChoice {
            theme: "catppuccin".to_string(),
            mode: ColorMode::System,
        },
        false,
    );
    assert_eq!(sys_light.theme.id, "catppuccin-latte");
    assert_eq!(sys_light.theme.theme_type, ThemeType::Light);

    // Single-look dark theme with Light ColorMode renders dark WITHOUT mutating saved ColorMode
    let dracula_in_light = store.active(
        &ThemeChoice {
            theme: "dracula".to_string(),
            mode: ColorMode::Light,
        },
        false,
    );
    assert_eq!(dracula_in_light.theme.id, "dracula");
    assert_eq!(dracula_in_light.theme.theme_type, ThemeType::Dark);
    assert_eq!(dracula_in_light.choice.mode, ColorMode::Light);
    assert!(dracula_in_light.problem.is_none());

    // Single-look light theme with Dark ColorMode renders light WITHOUT mutating saved ColorMode
    let paper_in_dark = store.active(
        &ThemeChoice {
            theme: "paper-only".to_string(),
            mode: ColorMode::Dark,
        },
        true,
    );
    assert_eq!(paper_in_dark.theme.id, "paper-only");
    assert_eq!(paper_in_dark.theme.theme_type, ThemeType::Light);
    assert_eq!(paper_in_dark.choice.mode, ColorMode::Dark);
    assert!(paper_in_dark.problem.is_none());

    // Missing theme falls back to Normie with a problem message
    let missing = store.active(
        &ThemeChoice {
            theme: "does-not-exist".to_string(),
            mode: ColorMode::Dark,
        },
        false,
    );
    assert_eq!(missing.theme_id, "normie");
    assert_eq!(missing.theme.id, "normie-dark");
    assert!(missing.problem.is_some());
}

#[test]
fn computes_semantic_theme_tokens_with_wcag_contrast_and_blending() {
    let store = ThemeStore::new(PathBuf::from("/nonexistent/normie-test-themes"));
    let dark = store.resolve("normie-dark").unwrap();
    let tokens = ThemeTokens::from_resolved(&dark);
    assert_eq!(tokens.ground, Rgba8::rgb(0x1a, 0x17, 0x25));
    assert_eq!(tokens.paper, Rgba8::rgb(0x22, 0x1e, 0x30));
    assert_eq!(tokens.sel, Rgba8::rgb(0x2b, 0x25, 0x45));
    assert_eq!(tokens.fg, Rgba8::rgb(0xec, 0xe9, 0xf7));
    assert_eq!(tokens.accent, Rgba8::rgb(0xb4, 0x9b, 0xff));
    assert_eq!(tokens.accent_fg, Rgba8::rgb(0x1a, 0x17, 0x25));
    assert_eq!(tokens.ansi[5], Rgba8::rgb(0xb4, 0x9b, 0xff)); // magenta
    assert_eq!(tokens.ansi[3], Rgba8::rgb(0xff, 0xd1, 0x66)); // yellow
    assert_eq!(tokens.ansi[6], Rgba8::rgb(0x7e, 0xe0, 0xe0)); // cyan

    // Low-contrast foreground must be lifted to >= 4.5 WCAG contrast against ground
    let mut low_colors = std::collections::BTreeMap::new();
    low_colors.insert("editor.background".to_string(), "#111111".to_string());
    low_colors.insert("editor.foreground".to_string(), "#222222".to_string());
    low_colors.insert("editorGroup.border".to_string(), "#00000000".to_string()); // zero-alpha ignored
    let lifted = ThemeTokens::from_colors(&low_colors, ThemeType::Dark);
    let fg_hex = lifted.fg.to_hex_rgb();
    assert!(
        contrast(&fg_hex, "#111111") >= 4.5,
        "expected lifted fg {fg_hex} to have >= 4.5 contrast on #111111"
    );
    // Zero-alpha border should fall back to mixed surface rather than #111111
    assert_ne!(lifted.line, lifted.ground);
}
