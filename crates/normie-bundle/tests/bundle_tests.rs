use normie_bundle::bundle::{
    BundleConfig, NotaryConfig, assemble_app_bundle, notarytool_submit_args, package_release,
    should_include_shipit,
};
use normie_bundle::icon::render_icns_from_svg;
use normie_bundle::plist::{BundleMetadata, is_empty_entitlements, render_info_plist};
use normie_bundle::shipit::{build_shipit_binary, resolve_launch_target};
use normie_bundle::sign::{
    LOCAL_SIGNING_IDENTITY, NORMIE_TEAM_ID, SigningIdentity, SigningPolicy, build_codesign_args,
    parse_security_identities, select_signing_identity,
};
use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

#[test]
fn info_plist_contains_required_normie_keys_and_validates_with_plutil() {
    let meta = BundleMetadata::normie("0.2.0");
    let xml = render_info_plist(&meta);

    assert!(xml.contains("<key>CFBundleIdentifier</key>\n  <string>dev.normie.app</string>"));
    assert!(xml.contains("<key>CFBundleExecutable</key>\n  <string>Normie</string>"));
    assert!(xml.contains("<key>LSMinimumSystemVersion</key>\n  <string>13.0</string>"));
    assert!(xml.contains("<key>CFBundleShortVersionString</key>\n  <string>0.2.0</string>"));
    assert!(xml.contains("<key>CFBundleVersion</key>\n  <string>0.2.0</string>"));
    assert!(xml.contains("<key>CFBundleIconFile</key>\n  <string>AppIcon.icns</string>"));

    let dir = std::env::temp_dir().join(format!("normie-plist-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let plist_path = dir.join("Info.plist");
    std::fs::write(&plist_path, &xml).unwrap();

    let status = Command::new("/usr/bin/plutil")
        .args(["-lint", "-s"])
        .arg(&plist_path)
        .status()
        .expect("run plutil");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(status.success(), "plutil -lint failed");
}

#[test]
fn repo_entitlements_file_is_empty_dict_without_allow_jit() {
    let entitlements_path = repo_root().join("build/entitlements.mac.plist");
    let contents =
        std::fs::read_to_string(&entitlements_path).expect("read entitlements.mac.plist");

    assert!(
        !contents.contains("com.apple.security.cs.allow-jit"),
        "allow-jit must be removed on rust branch"
    );
    assert!(
        is_empty_entitlements(&contents),
        "entitlements.mac.plist should be an empty dict"
    );

    let out = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(&entitlements_path)
        .output()
        .expect("run plutil");
    assert!(out.status.success(), "plutil failed");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
}

#[test]
fn renders_app_icon_icns_from_repo_svg_without_electron() {
    let svg_path = repo_root().join("build/icon.svg");
    let dir = std::env::temp_dir().join(format!("normie-icon-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let icns_path = dir.join("AppIcon.icns");

    render_icns_from_svg(&svg_path, &icns_path).expect("render AppIcon.icns");

    let bytes = std::fs::read(&icns_path).expect("read AppIcon.icns");
    assert!(bytes.len() > 1024, "AppIcon.icns should be non-trivial");
    assert_eq!(&bytes[..4], b"icns", "valid Apple ICNS header");

    let iconset_dir = dir.join("Roundtrip.iconset");
    let status = Command::new("/usr/bin/iconutil")
        .args(["--convert", "iconset", "--output"])
        .arg(&iconset_dir)
        .arg(&icns_path)
        .status()
        .expect("run iconutil");
    assert!(status.success(), "iconutil roundtrip failed");
    assert!(iconset_dir.join("icon_512x512@2x.png").is_file());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn selects_developer_id_then_local_signing_then_ad_hoc_and_enforces_release_policy() {
    let security_output = "\
  1) AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA \"Normie Local Signing\"
  2) BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB \"Developer ID Application: Other (1111111111)\"
  3) CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC \"Developer ID Application: Chris Bailey (5U2B7W5F39)\"
     3 valid identities found
";
    let parsed = parse_security_identities(security_output);
    assert_eq!(parsed.len(), 3);

    // Prefers matching Team ID 5U2B7W5F39 Developer ID
    let dev_id = select_signing_identity(
        &parsed,
        &SigningPolicy {
            require_developer_id: true,
            required_team_id: Some(NORMIE_TEAM_ID.to_string()),
            ..SigningPolicy::default()
        },
    )
    .expect("select team Developer ID");
    assert_eq!(
        dev_id,
        SigningIdentity::DeveloperId(
            "Developer ID Application: Chris Bailey (5U2B7W5F39)".to_string()
        )
    );

    let args = build_codesign_args(
        &dev_id,
        Some(PathBuf::from("build/entitlements.mac.plist").as_path()),
        PathBuf::from("dist/Normie.app").as_path(),
    );
    assert!(args.windows(2).any(|w| w == ["--options", "runtime"]));
    assert!(args.contains(&"--timestamp".to_string()));

    // Falls back to Normie Local Signing when no Developer ID is present
    let local = select_signing_identity(
        &[LOCAL_SIGNING_IDENTITY.to_string()],
        &SigningPolicy::default(),
    )
    .expect("fallback to local signing");
    assert_eq!(
        local,
        SigningIdentity::LocalSelfSigned(LOCAL_SIGNING_IDENTITY.to_string())
    );
    let local_args = build_codesign_args(&local, None, PathBuf::from("Normie.app").as_path());
    assert!(!local_args.contains(&"runtime".to_string()));
    assert!(!local_args.contains(&"--timestamp".to_string()));

    // Falls back to ad-hoc when keychain has no identities
    let adhoc = select_signing_identity(&[], &SigningPolicy::default()).expect("fallback ad-hoc");
    assert_eq!(adhoc, SigningIdentity::AdHoc);
    assert_eq!(adhoc.as_codesign_arg(), "-");

    // Release policy rejects ad-hoc and local fallback
    let err = select_signing_identity(
        &[LOCAL_SIGNING_IDENTITY.to_string()],
        &SigningPolicy {
            require_developer_id: true,
            required_team_id: Some(NORMIE_TEAM_ID.to_string()),
            ..SigningPolicy::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("Developer ID"));
}

#[test]
fn shipit_trampoline_resolves_target_and_launches_app_via_open() {
    let dir = std::env::temp_dir().join(format!("normie-shipit-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let app_dir = dir.join("DummyTarget.app");
    let macos_dir = app_dir.join("Contents/MacOS");
    std::fs::create_dir_all(&macos_dir).unwrap();

    // Target resolution: explicit argv[2]
    let resolved = resolve_launch_target(
        &[
            "/Applications/Normie.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt"
                .into(),
            "___launch___".into(),
            app_dir.to_string_lossy().into_owned(),
        ],
        None,
    )
    .expect("resolve explicit target");
    assert_eq!(resolved, app_dir);

    // Target resolution: fallback to enclosing .app bundle when argv[2] is omitted
    let exe_path =
        app_dir.join("Contents/Frameworks/Squirrel.framework/Versions/A/Resources/ShipIt");
    let inferred = resolve_launch_target(
        &[
            exe_path.to_string_lossy().into_owned(),
            "___launch___".into(),
        ],
        Some(&exe_path),
    )
    .expect("infer enclosing .app");
    assert_eq!(inferred, app_dir);

    // Rejects unknown command
    assert!(
        resolve_launch_target(&["ShipIt".into(), "--bogus".into()], None).is_err(),
        "non-launch invocation should error"
    );

    // Build a tiny headless test .app that writes a marker file when launched via `/usr/bin/open`
    let marker = dir.join("launched.marker");
    let dummy_bin = macos_dir.join("DummyTarget");
    let dummy_src = format!(
        "fn main() {{ std::fs::write({:?}, b\"launched\").unwrap(); }}\n",
        marker.to_string_lossy()
    );
    let rustc_status = Command::new("rustc")
        .args(["--edition", "2024", "-", "-o"])
        .arg(&dummy_bin)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(dummy_src.as_bytes())?;
            child.wait()
        })
        .expect("compile dummy app");
    assert!(rustc_status.success());

    let dummy_plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>dev.normie.test.shipit-dummy</string>
  <key>CFBundleExecutable</key>
  <string>DummyTarget</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.2.0</string>
  <key>CFBundleVersion</key>
  <string>0.2.0</string>
  <key>LSUIElement</key>
  <true/>
</dict>
</plist>
"#;
    std::fs::write(app_dir.join("Contents/Info.plist"), dummy_plist).unwrap();
    let cs = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&app_dir)
        .status()
        .expect("codesign dummy app");
    assert!(cs.success());

    let shipit_bin = dir.join("ShipIt");
    build_shipit_binary(&shipit_bin).expect("build ShipIt trampoline");

    // Non-launch invocation fails cleanly
    let bad = Command::new(&shipit_bin)
        .arg("--not-launch")
        .status()
        .expect("run ShipIt bad args");
    assert!(!bad.success());

    // `___launch___ <app>` launches DummyTarget.app via `/usr/bin/open`
    let ok = Command::new(&shipit_bin)
        .arg("___launch___")
        .arg(&app_dir)
        .status()
        .expect("run ShipIt launch");
    assert!(ok.success(), "ShipIt ___launch___ should exit 0");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !marker.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(marker.exists(), "DummyTarget.app should have been launched");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shipit_inclusion_defaults_to_v0_2_0_and_honors_flag_and_env() {
    assert!(should_include_shipit("0.2.0", None, None).unwrap());
    assert!(!should_include_shipit("0.2.1", None, None).unwrap());
    assert!(!should_include_shipit("0.2.0", Some(false), Some("1")).unwrap());
    assert!(should_include_shipit("0.2.1", Some(true), Some("0")).unwrap());
    assert!(should_include_shipit("0.2.1", None, Some("true")).unwrap());
    assert!(!should_include_shipit("0.2.0", None, Some("0")).unwrap());
    assert!(should_include_shipit("0.2.0", None, Some("maybe")).is_err());
}

#[test]
fn assembles_and_verifies_ad_hoc_normie_app_with_shipit_zip_and_dmg() {
    let dir = std::env::temp_dir().join(format!("normie-bundle-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Build a tiny Mach-O executable as the dummy Normie binary
    let dummy_normie_bin = dir.join("normie-bin");
    let rustc_status = Command::new("rustc")
        .args(["--edition", "2024", "-", "-o"])
        .arg(&dummy_normie_bin)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child.stdin.as_mut().unwrap().write_all(b"fn main() {}\n")?;
            child.wait()
        })
        .expect("compile dummy normie binary");
    assert!(rustc_status.success());

    let out_dir = dir.join("dist");
    let config = BundleConfig {
        version: "0.2.0".to_string(),
        app_binary: dummy_normie_bin.clone(),
        svg_icon: repo_root().join("build/icon.svg"),
        entitlements: Some(repo_root().join("build/entitlements.mac.plist")),
        out_dir: out_dir.clone(),
        include_shipit: true,
        shipit_bin: None,
        signing_policy: SigningPolicy {
            explicit_identity: Some("-".to_string()),
            require_developer_id: false,
            required_team_id: None,
        },
    };

    let packaged = package_release(&config, None).expect("package ad-hoc release");
    let app = &packaged.bundle.app_path;
    assert!(app.ends_with("Normie.app"));
    assert!(app.join("Contents/Info.plist").is_file());
    assert_eq!(
        std::fs::read(app.join("Contents/PkgInfo")).unwrap(),
        b"APPL????"
    );
    assert!(app.join("Contents/MacOS/Normie").is_file());
    assert!(app.join("Contents/Resources/AppIcon.icns").is_file());
    assert!(
        app.join("Contents/Frameworks/Squirrel.framework/Resources/ShipIt")
            .is_file(),
        "v0.2.0 bundle must include ShipIt trampoline"
    );

    // Verify strict deep code signature
    let verify = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict", "--verbose=2"])
        .arg(app)
        .status()
        .expect("run codesign verify");
    assert!(verify.success(), "codesign --verify --deep --strict failed");

    // Verify empty entitlements on signed bundle
    let ent = Command::new("/usr/bin/codesign")
        .args(["-d", "--entitlements", "-", "--xml"])
        .arg(app)
        .output()
        .expect("inspect entitlements");
    assert!(ent.status.success());
    let ent_xml = String::from_utf8_lossy(&ent.stdout);
    assert!(is_empty_entitlements(&ent_xml));

    // Verify zip & dmg artifacts exist and follow Squirrel-compatible naming
    assert!(packaged.zip_path.ends_with("Normie-0.2.0-arm64-mac.zip"));
    assert!(packaged.zip_path.is_file());
    assert!(packaged.dmg_path.ends_with("Normie-0.2.0-arm64.dmg"));
    assert!(packaged.dmg_path.is_file());

    // Verify notarytool CLI args formatting
    let notary = NotaryConfig {
        key_path: PathBuf::from("/tmp/AuthKey.p8"),
        key_id: "KEY123".to_string(),
        issuer: "ISSUER456".to_string(),
    };
    let n_args = notarytool_submit_args(&packaged.dmg_path, &notary);
    assert_eq!(n_args[0], "notarytool");
    assert_eq!(n_args[1], "submit");
    assert!(n_args.contains(&"--wait".to_string()));

    // Verify v0.2.1 omits ShipIt
    let out_v021 = dir.join("dist-021");
    let config_021 = BundleConfig {
        version: "0.2.1".to_string(),
        out_dir: out_v021,
        include_shipit: false,
        ..config
    };
    let bundle_021 = assemble_app_bundle(&config_021).expect("assemble v0.2.1");
    assert!(
        !bundle_021
            .app_path
            .join("Contents/Frameworks/Squirrel.framework/Resources/ShipIt")
            .exists(),
        "v0.2.1+ bundle should omit ShipIt"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
