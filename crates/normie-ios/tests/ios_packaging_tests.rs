use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn lint_and_parse_plist(path: &Path) -> Value {
    assert!(path.is_file(), "missing plist file: {}", path.display());

    let lint = Command::new("/usr/bin/plutil")
        .arg("-lint")
        .arg(path)
        .output()
        .expect("run plutil -lint");
    assert!(
        lint.status.success(),
        "plutil -lint failed for {}: {}{}",
        path.display(),
        String::from_utf8_lossy(&lint.stdout),
        String::from_utf8_lossy(&lint.stderr)
    );

    let json_out = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(path)
        .output()
        .expect("run plutil -convert json");
    assert!(
        json_out.status.success(),
        "plutil -convert json failed for {}: {}",
        path.display(),
        String::from_utf8_lossy(&json_out.stderr)
    );

    serde_json::from_slice(&json_out.stdout)
        .unwrap_or_else(|e| panic!("invalid JSON from {}: {e}", path.display()))
}

fn string_array_contains(val: &Value, expected: &str) -> bool {
    val.as_array()
        .is_some_and(|arr| arr.iter().any(|item| item.as_str() == Some(expected)))
}

#[test]
fn ios_info_plist_has_required_background_oauth_encryption_and_version_keys() {
    let plist_path = repo_root().join("ios/Normie/Normie/Info.plist");
    let plist = lint_and_parse_plist(&plist_path);

    assert!(
        string_array_contains(&plist["UIBackgroundModes"], "fetch"),
        "Info.plist UIBackgroundModes must include 'fetch': {plist}"
    );
    assert!(
        string_array_contains(
            &plist["BGTaskSchedulerPermittedIdentifiers"],
            "dev.normie.app.refresh"
        ),
        "Info.plist BGTaskSchedulerPermittedIdentifiers must include 'dev.normie.app.refresh': {plist}"
    );

    let url_types = plist["CFBundleURLTypes"]
        .as_array()
        .expect("Info.plist CFBundleURLTypes must be an array");
    let has_oauth_scheme = url_types.iter().any(|entry| {
        entry["CFBundleURLName"].as_str() == Some("dev.normie.app.oauth")
            && entry["CFBundleTypeRole"].as_str() == Some("Editor")
            && string_array_contains(
                &entry["CFBundleURLSchemes"],
                "$(GOOGLE_OAUTH_REVERSED_CLIENT_ID)",
            )
    });
    assert!(
        has_oauth_scheme,
        "Info.plist CFBundleURLTypes must declare $(GOOGLE_OAUTH_REVERSED_CLIENT_ID): {plist}"
    );

    assert_eq!(
        plist["ITSAppUsesNonExemptEncryption"],
        Value::Bool(false),
        "Info.plist ITSAppUsesNonExemptEncryption must be false"
    );
    assert_eq!(
        plist["CFBundleShortVersionString"].as_str(),
        Some("$(MARKETING_VERSION)")
    );
    assert_eq!(
        plist["CFBundleVersion"].as_str(),
        Some("$(CURRENT_PROJECT_VERSION)")
    );
    assert_eq!(
        plist["CFBundleIdentifier"].as_str(),
        Some("$(PRODUCT_BUNDLE_IDENTIFIER)")
    );
    for orientation in [
        "UIInterfaceOrientationPortrait",
        "UIInterfaceOrientationPortraitUpsideDown",
        "UIInterfaceOrientationLandscapeLeft",
        "UIInterfaceOrientationLandscapeRight",
    ] {
        assert!(
            string_array_contains(&plist["UISupportedInterfaceOrientations~ipad"], orientation),
            "Info.plist UISupportedInterfaceOrientations~ipad missing {orientation}: {plist}"
        );
    }
}

#[test]
fn ios_entitlements_declares_keychain_access_group() {
    let entitlements_path = repo_root().join("ios/Normie/Normie/Normie.entitlements");
    let entitlements = lint_and_parse_plist(&entitlements_path);

    assert!(
        string_array_contains(
            &entitlements["keychain-access-groups"],
            "$(AppIdentifierPrefix)dev.normie.app"
        ),
        "Normie.entitlements must declare $(AppIdentifierPrefix)dev.normie.app in keychain-access-groups: {entitlements}"
    );
}

#[test]
fn ios_privacy_manifest_declares_no_tracking_and_required_reason_apis() {
    let privacy_path = repo_root().join("ios/Normie/Normie/PrivacyInfo.xcprivacy");
    let privacy = lint_and_parse_plist(&privacy_path);

    assert_eq!(privacy["NSPrivacyTracking"], Value::Bool(false));
    assert_eq!(
        privacy["NSPrivacyTrackingDomains"].as_array().map(Vec::len),
        Some(0)
    );
    assert_eq!(
        privacy["NSPrivacyCollectedDataTypes"]
            .as_array()
            .map(Vec::len),
        Some(0)
    );

    let apis = privacy["NSPrivacyAccessedAPITypes"]
        .as_array()
        .expect("NSPrivacyAccessedAPITypes must be an array");

    for (category, reason) in [
        ("NSPrivacyAccessedAPICategoryUserDefaults", "CA92.1"),
        ("NSPrivacyAccessedAPICategoryFileTimestamp", "C617.1"),
        ("NSPrivacyAccessedAPICategorySystemBootTime", "35F9.1"),
    ] {
        let found = apis.iter().any(|entry| {
            entry["NSPrivacyAccessedAPIType"].as_str() == Some(category)
                && string_array_contains(&entry["NSPrivacyAccessedAPITypeReasons"], reason)
        });
        assert!(
            found,
            "PrivacyInfo.xcprivacy missing {category} reason {reason}: {privacy}"
        );
    }
}

#[test]
fn ios_export_options_uses_manual_app_store_connect_signing() {
    let export_path = repo_root().join("ios/ExportOptions.plist");
    let export_opts = lint_and_parse_plist(&export_path);

    assert_eq!(export_opts["method"].as_str(), Some("app-store-connect"));
    assert_eq!(export_opts["destination"].as_str(), Some("export"));
    assert_eq!(export_opts["signingStyle"].as_str(), Some("manual"));
    assert_eq!(
        export_opts["signingCertificate"].as_str(),
        Some("Apple Distribution")
    );
    assert_eq!(export_opts["teamID"].as_str(), Some("5U2B7W5F39"));
    assert_eq!(export_opts["uploadSymbols"], Value::Bool(true));
    assert_eq!(export_opts["stripSwiftSymbols"], Value::Bool(true));
    assert_eq!(
        export_opts["manageAppVersionAndBuildNumber"],
        Value::Bool(false)
    );

    let profile = export_opts["provisioningProfiles"]["dev.normie.app"]
        .as_str()
        .expect("ExportOptions.plist must map dev.normie.app in provisioningProfiles");
    assert!(
        !profile.trim().is_empty(),
        "provisioningProfiles[dev.normie.app] must be non-empty"
    );
}

#[test]
fn xcodeproj_wires_entitlements_privacy_manifest_and_oauth_build_setting() {
    let pbxproj_path = repo_root().join("ios/Normie/Normie.xcodeproj/project.pbxproj");
    let pbxproj = std::fs::read_to_string(&pbxproj_path).expect("read project.pbxproj");

    let entitlement_refs = pbxproj
        .matches("CODE_SIGN_ENTITLEMENTS = Normie/Normie.entitlements;")
        .count();
    assert!(
        entitlement_refs >= 2,
        "expected Debug and Release CODE_SIGN_ENTITLEMENTS in project.pbxproj, found {entitlement_refs}"
    );

    assert!(
        pbxproj.contains("PrivacyInfo.xcprivacy in Resources"),
        "PrivacyInfo.xcprivacy must be included in PBXResourcesBuildPhase"
    );
    assert!(
        pbxproj.contains("GOOGLE_OAUTH_REVERSED_CLIENT_ID = "),
        "project.pbxproj must define GOOGLE_OAUTH_REVERSED_CLIENT_ID default build setting"
    );
    assert!(
        pbxproj.contains("PRODUCT_BUNDLE_IDENTIFIER = dev.normie.app;"),
        "project.pbxproj must preserve PRODUCT_BUNDLE_IDENTIFIER = dev.normie.app"
    );
    assert!(
        pbxproj.contains("GoogleOAuthPresenter.swift in Sources"),
        "GoogleOAuthPresenter.swift must be included in PBXSourcesBuildPhase"
    );
    let universal_family_refs = pbxproj.matches("TARGETED_DEVICE_FAMILY = \"1,2\";").count();
    assert!(
        universal_family_refs >= 2,
        "expected universal TARGETED_DEVICE_FAMILY = \"1,2\" in project.pbxproj, found {universal_family_refs}"
    );
    assert!(
        pbxproj.contains("Assets.xcassets in Resources"),
        "Assets.xcassets must be included in PBXResourcesBuildPhase"
    );
    let appicon_refs = pbxproj
        .matches("ASSETCATALOG_COMPILER_APPICON_NAME = AppIcon;")
        .count();
    assert!(
        appicon_refs >= 2,
        "expected ASSETCATALOG_COMPILER_APPICON_NAME = AppIcon in Debug and Release, found {appicon_refs}"
    );
    let appicon_png =
        repo_root().join("ios/Normie/Normie/Assets.xcassets/AppIcon.appiconset/AppIcon.png");
    assert!(appicon_png.is_file(), "missing {}", appicon_png.display());
    let sips_out = Command::new("/usr/bin/sips")
        .args(["-g", "pixelWidth", "-g", "pixelHeight", "-g", "hasAlpha"])
        .arg(&appicon_png)
        .output()
        .expect("run sips on AppIcon.png");
    assert!(sips_out.status.success(), "sips failed on AppIcon.png");
    let sips_txt = String::from_utf8_lossy(&sips_out.stdout);
    assert!(
        sips_txt.contains("pixelWidth: 1024")
            && sips_txt.contains("pixelHeight: 1024")
            && sips_txt.contains("hasAlpha: no"),
        "AppIcon.png must be opaque 1024x1024 RGB, got:\n{sips_txt}"
    );

    let header_path = repo_root().join("crates/normie-ios/include/normie_ios.h");
    let header = std::fs::read_to_string(&header_path).expect("read normie_ios.h");
    for sym in [
        "normie_ios_set_google_oauth_client",
        "normie_ios_register_oauth_handler",
        "normie_ios_complete_gmail_oauth",
        "normie_ios_prepare_notifications",
        "normie_ios_bg_refresh_cancel_new",
        "normie_ios_bg_refresh_cancel",
        "normie_ios_bg_refresh_cancel_free",
        "normie_ios_bg_refresh_run",
    ] {
        assert!(
            header.contains(sym),
            "normie_ios.h missing OAuth/BG C FFI symbol `{sym}`"
        );
    }

    let app_delegate =
        std::fs::read_to_string(repo_root().join("ios/Normie/Normie/AppDelegate.swift"))
            .expect("read AppDelegate.swift");
    assert!(
        app_delegate.contains("BGTaskScheduler.shared.register")
            && app_delegate.contains("dev.normie.app.refresh"),
        "AppDelegate.swift must register BGAppRefreshTask dev.normie.app.refresh at launch"
    );
}

#[test]
fn testflight_workflow_uses_stored_certificates_and_manual_signing() {
    let workflow_path = repo_root().join(".github/workflows/ios-testflight.yml");
    let workflow = std::fs::read_to_string(&workflow_path)
        .unwrap_or_else(|e| panic!("missing {}: {e}", workflow_path.display()));

    for required in [
        "aarch64-apple-ios",
        "./scripts/ios-build-xcframework.sh --target device --release",
        "IOS_CSC_LINK",
        "IOS_CSC_KEY_PASSWORD",
        "IOS_PROVISIONING_PROFILE",
        "APPLE_API_KEY_P8",
        "APPLE_API_KEY_ID",
        "APPLE_API_ISSUER",
        "CODE_SIGN_STYLE=Manual",
        "xcodebuild archive",
        "xcodebuild -exportArchive",
        "xcrun altool --upload-app",
    ] {
        assert!(
            workflow.contains(required),
            "ios-testflight.yml missing expected step/token `{required}`"
        );
    }

    for forbidden in ["-allowProvisioningUpdates", "-authenticationKeyPath"] {
        assert!(
            !workflow.contains(forbidden),
            "ios-testflight.yml must NOT use ephemeral cert minting flag `{forbidden}`"
        );
    }
}

#[test]
fn xcframework_build_script_prints_usage_and_rejects_unknown_flags() {
    let script_path = repo_root().join("scripts/ios-build-xcframework.sh");
    let help = Command::new("bash")
        .arg(&script_path)
        .arg("--help")
        .output()
        .expect("run ios-build-xcframework.sh --help");
    assert!(help.status.success(), "--help must succeed");
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("--target sim|device|all|sim-x86_64"));
    assert!(stdout.contains("--release"));

    let bad = Command::new("bash")
        .arg(&script_path)
        .arg("--bogus-flag")
        .output()
        .expect("run ios-build-xcframework.sh --bogus-flag");
    assert!(!bad.status.success(), "unknown flag must fail");
}
