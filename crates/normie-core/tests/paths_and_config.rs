use normie_core::config::{
    Appearance, ColorMode, ColumnWidth, Density, FontChoice, FontFamily, Settings,
    load_settings_or_default, save_settings_atomic,
};
use normie_core::domain::{parse_thread_key, thread_row_key};
use normie_core::paths::{
    PathInputs, is_ignored_legacy_file, resolve_db_path, resolve_user_data_dir,
    resolve_user_data_dir_for,
};
use std::path::PathBuf;

#[test]
fn resolves_lowercase_normie_user_data_dir_and_honors_overrides() {
    let inputs = PathInputs {
        home_dir: Some(PathBuf::from("/Users/chris")),
        normie_user_data: None,
        normie_db: None,
        use_fake: false,
    };
    let dir = resolve_user_data_dir(&inputs).expect("user data dir");
    if cfg!(any(target_os = "macos", target_os = "ios")) {
        assert_eq!(
            dir,
            PathBuf::from("/Users/chris/Library/Application Support/normie")
        );
    } else {
        assert_eq!(dir, PathBuf::from("/Users/chris/.local/share/normie"));
    }

    assert_eq!(resolve_db_path(&dir, &inputs), dir.join("normie.sqlite"),);

    let fake_inputs = PathInputs {
        use_fake: true,
        ..inputs.clone()
    };
    assert_eq!(
        resolve_db_path(&dir, &fake_inputs),
        dir.join("normie-fake.sqlite"),
    );

    let db_override = PathInputs {
        normie_db: Some(PathBuf::from("/tmp/custom-normie.sqlite")),
        ..fake_inputs
    };
    assert_eq!(
        resolve_db_path(&dir, &db_override),
        PathBuf::from("/tmp/custom-normie.sqlite"),
    );

    let user_data_override = PathInputs {
        normie_user_data: Some(PathBuf::from("/tmp/normie-test-data")),
        ..inputs
    };
    assert_eq!(
        resolve_user_data_dir(&user_data_override).unwrap(),
        PathBuf::from("/tmp/normie-test-data"),
    );
}

#[test]
fn resolves_ios_user_data_dir_under_library_application_support_and_honors_injection() {
    let sandbox_home = PathBuf::from("/var/mobile/Containers/Data/Application/UUID-1234");
    let inputs = PathInputs {
        home_dir: Some(sandbox_home.clone()),
        normie_user_data: None,
        normie_db: None,
        use_fake: false,
    };

    assert_eq!(
        resolve_user_data_dir_for(&inputs, "ios").expect("ios user data dir"),
        sandbox_home.join("Library/Application Support/normie")
    );
    assert_eq!(
        resolve_user_data_dir_for(&inputs, "macos").expect("macos user data dir"),
        sandbox_home.join("Library/Application Support/normie")
    );

    // Host injection via `PathInputs.normie_user_data` works without `HOME`.
    let injected = PathInputs {
        home_dir: None,
        normie_user_data: Some(PathBuf::from(
            "/var/mobile/Containers/Data/Application/UUID-1234/Library/Application Support/normie",
        )),
        normie_db: None,
        use_fake: false,
    };
    assert_eq!(
        resolve_user_data_dir_for(&injected, "ios").expect("injected ios user data dir"),
        PathBuf::from(
            "/var/mobile/Containers/Data/Application/UUID-1234/Library/Application Support/normie"
        )
    );
    assert_eq!(
        resolve_user_data_dir(&injected).expect("injected user data dir"),
        PathBuf::from(
            "/var/mobile/Containers/Data/Application/UUID-1234/Library/Application Support/normie"
        )
    );
}

#[test]
fn ignores_electron_snapshot_json() {
    assert!(is_ignored_legacy_file("snapshot.json"));
    assert!(is_ignored_legacy_file(
        "/Users/chris/Library/Application Support/normie/snapshot.json"
    ));
    assert!(!is_ignored_legacy_file("normie.sqlite"));
    assert!(!is_ignored_legacy_file("settings.json"));
}

#[test]
fn thread_row_key_roundtrips_account_id_with_colons() {
    let account_id = "gmail:me+work@example.com";
    let thread_key = "1798:thread:abc";
    let combined = thread_row_key(account_id, thread_key);
    assert_eq!(combined, "gmail%3Ame%2Bwork%40example.com:1798:thread:abc");
    let (parsed_account, parsed_thread) = parse_thread_key(&combined).expect("valid key");
    assert_eq!(parsed_account, account_id);
    assert_eq!(parsed_thread, thread_key);
}

#[test]
fn settings_loader_uses_defaults_for_missing_or_partial_json() {
    let tmp = std::env::temp_dir().join(format!("normie-cfg-test-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&tmp);

    let missing = load_settings_or_default(&tmp);
    assert_eq!(missing, Settings::default());
    assert_eq!(missing.color_mode, ColorMode::System);
    assert_eq!(missing.appearance, Appearance::default());
    assert_eq!(missing.appearance.family, FontFamily::Geist);
    assert_eq!(missing.appearance.font, FontChoice::Sans);
    assert_eq!(missing.appearance.density, Density::Comfortable);
    assert_eq!(missing.appearance.row_height_px(), 44.0);
    assert_eq!(missing.appearance.column_width_px(), 720.0);
    assert_eq!(ColumnWidth::Narrow.width_px(), 600.0);
    assert_eq!(ColumnWidth::Standard.width_px(), 720.0);
    assert_eq!(ColumnWidth::Wide.width_px(), 900.0);

    std::fs::write(
        &tmp,
        r#"{"colorMode":"dark","appearance":{"family":"katagami","density":"compact"}}"#,
    )
    .unwrap();
    let partial = load_settings_or_default(&tmp);
    assert_eq!(partial.color_mode, ColorMode::Dark);
    assert_eq!(partial.appearance.family, FontFamily::Katagami);
    assert_eq!(partial.appearance.density, Density::Compact);
    assert_eq!(partial.appearance.row_height_px(), 36.0);
    std::fs::remove_file(&tmp).ok();
}

#[test]
fn saves_settings_atomically_and_preserves_extra_fields_and_electron_migration() {
    let dir = std::env::temp_dir().join(format!("normie-cfg-atomic-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let settings_path = dir.join("settings.json");

    // Electron v0.1.3 nested theme object + openAtLogin field
    std::fs::write(
        &settings_path,
        r#"{"openAtLogin":false,"theme":{"theme":"catppuccin","mode":"dark"},"appearance":{"family":"geist","font":"round","size":99}}"#,
    )
    .unwrap();

    let loaded = load_settings_or_default(&settings_path);
    assert_eq!(loaded.theme, "catppuccin");
    assert_eq!(loaded.color_mode, ColorMode::Dark);
    // Invalid font for Geist ("round") falls back to Sans; out-of-range size clamps/falls back
    assert_eq!(loaded.appearance.font, FontChoice::Sans);
    assert_eq!(loaded.appearance.size, 13);
    assert_eq!(loaded.launch_at_login, Some(false));
    assert!(!loaded.launch_at_login_enabled());
    assert!(Settings::default().launch_at_login_enabled());

    let updated = Settings {
        theme: "dracula".to_string(),
        color_mode: ColorMode::Light,
        appearance: Appearance {
            family: FontFamily::Katagami,
            font: FontChoice::Round,
            size: 15,
            density: Density::Roomy,
            width: ColumnWidth::Wide,
            reduce_motion: true,
        },
        launch_at_login: Some(false),
    };
    save_settings_atomic(&settings_path, &updated).expect("atomic save succeeds");

    let reloaded = load_settings_or_default(&settings_path);
    assert_eq!(reloaded, updated);
    assert_eq!(
        Settings::from_json_str(r#"{"launchAtLogin":true}"#).launch_at_login,
        Some(true)
    );

    // Preserved unrelated keys and left no temp files behind
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(
        raw.get("openAtLogin").and_then(|v| v.as_bool()),
        Some(false)
    );
    let entries: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries, vec!["settings.json".to_string()]);

    let _ = std::fs::remove_dir_all(&dir);
}
