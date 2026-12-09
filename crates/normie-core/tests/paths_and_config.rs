use normie_core::config::{
    Appearance, ColorMode, Density, FontChoice, FontFamily, Settings, load_settings_or_default,
};
use normie_core::domain::{parse_thread_key, thread_row_key};
use normie_core::paths::{
    PathInputs, is_ignored_legacy_file, resolve_db_path, resolve_user_data_dir,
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
    if cfg!(target_os = "macos") {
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
