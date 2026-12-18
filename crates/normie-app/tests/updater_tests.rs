#![cfg(target_os = "macos")]

use normie_app::updater::{
    CodeSignPolicy, UpdateState, Updater, UpdaterConfig, extract_zip_with_ditto, find_app_bundle,
    install_app_bundle, is_destination_writable, is_newer_version, parse_update_manifest,
    read_bundle_info, relaunch_command_args, sha256_file_hex, strip_quarantine_xattr,
    verify_app_signature, verify_file_sha256,
};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use tempfile::TempDir;

#[test]
fn parses_latest_mac_json_and_compares_semver() {
    let valid_sha = "A".repeat(64);
    let raw = format!(
        r#"{{
            "version": "0.2.1",
            "url": "https://github.com/xchrisbailey/normie/releases/download/v0.2.1/Normie-0.2.1-arm64-mac.zip",
            "sha256": "{valid_sha}",
            "size": 1234567,
            "notes": "Bug fixes and faster inbox scrolling"
        }}"#
    );

    let manifest = parse_update_manifest(&raw).expect("valid latest-mac.json should parse");
    assert_eq!(manifest.version, "0.2.1");
    assert_eq!(
        manifest.url,
        "https://github.com/xchrisbailey/normie/releases/download/v0.2.1/Normie-0.2.1-arm64-mac.zip"
    );
    assert_eq!(manifest.sha256, "a".repeat(64));
    assert_eq!(manifest.size, 1_234_567);
    assert_eq!(manifest.notes, "Bug fixes and faster inbox scrolling");

    // Missing `notes` defaults to empty string.
    let no_notes = format!(
        r#"{{"version":"0.2.2","url":"http://127.0.0.1:8080/Normie.zip","sha256":"{}","size":42}}"#,
        "b".repeat(64)
    );
    let manifest_no_notes = parse_update_manifest(&no_notes).expect("missing notes should default");
    assert_eq!(manifest_no_notes.notes, "");

    // Invalid manifests rejected cleanly.
    assert!(parse_update_manifest("not json").is_err());
    assert!(
        parse_update_manifest(&format!(
            r#"{{"version":"not-semver","url":"https://example.com/a.zip","sha256":"{}","size":10}}"#,
            "c".repeat(64)
        ))
        .is_err()
    );
    assert!(
        parse_update_manifest(&format!(
            r#"{{"version":"0.2.1","url":"file:///tmp/a.zip","sha256":"{}","size":10}}"#,
            "c".repeat(64)
        ))
        .is_err()
    );
    assert!(
        parse_update_manifest(
            r#"{"version":"0.2.1","url":"https://example.com/a.zip","sha256":"short","size":10}"#
        )
        .is_err()
    );

    // SemVer ordering.
    assert!(is_newer_version("0.2.1", "0.2.0").unwrap());
    assert!(is_newer_version("v0.3.0", "0.2.0").unwrap());
    assert!(!is_newer_version("0.2.0", "0.2.0").unwrap());
    assert!(!is_newer_version("0.1.9", "0.2.0").unwrap());
    assert!(is_newer_version("0.2.1", "0.2.1-beta.1").unwrap());
    assert!(!is_newer_version("0.2.1-beta.1", "0.2.1").unwrap());
}

#[test]
fn verifies_sha256_pass_and_mismatch() {
    let tmp = TempDir::new().expect("temp dir");
    let file = tmp.path().join("sample.bin");
    // Known FIPS 180-4 test vector: SHA-256("abc")
    std::fs::write(&file, b"abc").expect("write sample");
    let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    assert_eq!(sha256_file_hex(&file).unwrap(), expected);
    verify_file_sha256(&file, expected, Some(3)).expect("matching sha256 and size should pass");
    verify_file_sha256(&file, &expected.to_ascii_uppercase(), None)
        .expect("uppercase hex should match");

    let wrong_hash = "0".repeat(64);
    assert!(verify_file_sha256(&file, &wrong_hash, Some(3)).is_err());
    assert!(verify_file_sha256(&file, expected, Some(999)).is_err());
}

fn build_test_app_bundle(
    parent: &Path,
    bundle_id: &str,
    version: &str,
    sign_adhoc: bool,
) -> std::path::PathBuf {
    let app = parent.join("Normie.app");
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    std::fs::create_dir_all(&macos).unwrap();
    std::fs::create_dir_all(&resources).unwrap();

    // Copy a small signed macOS Mach-O executable as our bundle binary, then re-sign the bundle.
    let exe = macos.join("Normie");
    std::fs::copy("/usr/bin/true", &exe).unwrap();

    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>Normie</string>
  <key>CFBundleIdentifier</key>
  <string>{bundle_id}</string>
  <key>CFBundleName</key>
  <string>Normie</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>{version}</string>
  <key>CFBundleVersion</key>
  <string>{version}</string>
</dict>
</plist>
"#
    );
    std::fs::write(contents.join("Info.plist"), plist).unwrap();
    std::fs::write(contents.join("PkgInfo"), b"APPL????").unwrap();
    std::fs::write(resources.join("marker.txt"), format!("version={version}")).unwrap();

    if sign_adhoc {
        let status = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&app)
            .status()
            .expect("run codesign");
        assert!(status.success(), "codesign ad-hoc failed");
    }

    app
}

#[test]
fn extracts_zip_verifies_signature_and_strips_quarantine() {
    let tmp = TempDir::new().expect("temp dir");
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let app = build_test_app_bundle(&src_dir, "dev.normie.app", "0.2.1", true);

    let zip_path = tmp.path().join("Normie-0.2.1-arm64-mac.zip");
    let ditto_zip = Command::new("/usr/bin/ditto")
        .args(["-ck", "--keepParent"])
        .arg(&app)
        .arg(&zip_path)
        .status()
        .expect("run ditto -ck");
    assert!(ditto_zip.success(), "ditto zip creation failed");

    let extract_dir = tmp.path().join("extracted");
    std::fs::create_dir_all(&extract_dir).unwrap();
    extract_zip_with_ditto(&zip_path, &extract_dir).expect("ditto -xk extraction should pass");

    let extracted_app = find_app_bundle(&extract_dir).expect("find Normie.app in extracted dir");
    let (bundle_id, version) = read_bundle_info(&extracted_app).expect("read Info.plist");
    assert_eq!(bundle_id, "dev.normie.app");
    assert_eq!(version, "0.2.1");

    // Ad-hoc signature passes custom identifier requirement, but fails strict Developer ID Team policy.
    let test_policy = CodeSignPolicy::Requirement(r#"identifier "dev.normie.app""#.to_string());
    verify_app_signature(&extracted_app, &test_policy).expect("ad-hoc identifier check passes");
    assert!(
        verify_app_signature(&extracted_app, &CodeSignPolicy::normie_release()).is_err(),
        "ad-hoc app must be rejected by Team 5U2B7W5F39 Developer ID policy"
    );

    // Apply com.apple.quarantine xattr and ensure strip_quarantine_xattr removes it recursively.
    let plist_path = extracted_app.join("Contents/Info.plist");
    for target in [&extracted_app, &plist_path] {
        let st = Command::new("/usr/bin/xattr")
            .args(["-w", "com.apple.quarantine", "0081;65a00000;Safari;"])
            .arg(target)
            .status()
            .expect("set quarantine xattr");
        assert!(st.success());
    }

    strip_quarantine_xattr(&extracted_app).expect("strip quarantine should succeed");
    for target in [&extracted_app, &plist_path] {
        let out = Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(target)
            .output()
            .expect("check quarantine xattr");
        assert!(
            !out.status.success(),
            "com.apple.quarantine must be removed from {}",
            target.display()
        );
    }

    // Tampering a resource inside the signed bundle causes SecStaticCodeCheckValidityWithErrors to fail.
    std::fs::write(
        extracted_app.join("Contents/Resources/marker.txt"),
        b"tampered",
    )
    .unwrap();
    assert!(
        verify_app_signature(&extracted_app, &test_policy).is_err(),
        "tampered bundle must fail signature validation"
    );
}

#[test]
fn swaps_app_bundle_atomically_with_flock_and_renamex_np() {
    let tmp = TempDir::new().expect("temp dir");
    let apps_dir = tmp.path().join("Applications");
    let stage_dir = tmp.path().join("stage");
    std::fs::create_dir_all(&apps_dir).unwrap();
    std::fs::create_dir_all(&stage_dir).unwrap();

    let live_app = build_test_app_bundle(&apps_dir, "dev.normie.app", "0.2.0", true);
    let staged_app = build_test_app_bundle(&stage_dir, "dev.normie.app", "0.2.1", true);

    assert!(is_destination_writable(&live_app));
    install_app_bundle(&staged_app, &live_app).expect("atomic swap should succeed");

    let (bundle_id, version) = read_bundle_info(&live_app).expect("read swapped Info.plist");
    assert_eq!(bundle_id, "dev.normie.app");
    assert_eq!(version, "0.2.1");
    let marker = std::fs::read_to_string(live_app.join("Contents/Resources/marker.txt")).unwrap();
    assert_eq!(marker, "version=0.2.1");

    // No stale .Normie.app.install-* staging directories remain.
    let leftovers: Vec<_> = std::fs::read_dir(&apps_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(".Normie.app.install-"))
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "stale staging dirs remained: {leftovers:?}"
    );

    let (cmd, args) = relaunch_command_args(&live_app);
    assert_eq!(cmd, "/bin/sh");
    assert!(args.iter().any(|a| a.contains("/usr/bin/open -n")));
    assert!(
        args.iter()
            .any(|a| a == live_app.to_string_lossy().as_ref())
    );
}

struct RestorePermissions {
    dir: std::path::PathBuf,
}

impl Drop for RestorePermissions {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o755));
    }
}

fn spawn_test_http_server<F>(handler: F) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>)
where
    F: Fn(&str, &str) -> (u16, &'static str, Vec<u8>) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.set_nonblocking(true).expect("set nonblocking");
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let base_srv = base_url.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, content_type, body) = handler(&base_srv, path);
                    let reason = match status {
                        200 => "OK",
                        204 => "No Content",
                        404 => "Not Found",
                        _ => "Error",
                    };
                    let head = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    (base_url, stop, handle)
}

#[test]
fn falls_back_to_manual_download_when_destination_is_not_writable() {
    let tmp = TempDir::new().expect("temp dir");
    let apps_dir = tmp.path().join("Applications");
    std::fs::create_dir_all(&apps_dir).unwrap();
    let target_app = build_test_app_bundle(&apps_dir, "dev.normie.app", "0.2.0", true);

    std::fs::set_permissions(&apps_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let _restore = RestorePermissions {
        dir: apps_dir.clone(),
    };
    assert!(!is_destination_writable(&target_app));

    let download_url = "https://github.com/xchrisbailey/normie/releases/download/v0.2.1/Normie-0.2.1-arm64-mac.zip";
    let sha = "d".repeat(64);
    let manifest_json = format!(
        r#"{{"version":"0.2.1","url":"{download_url}","sha256":"{sha}","size":1000,"notes":"Manual fallback test"}}"#
    );

    let (base_url, stop, server_handle) = spawn_test_http_server(move |_, path| {
        if path == "/latest-mac.json" {
            (200, "application/json", manifest_json.as_bytes().to_vec())
        } else {
            (404, "text/plain", b"not found".to_vec())
        }
    });

    let updater = Updater::new(UpdaterConfig {
        feed_url: format!("{base_url}/latest-mac.json"),
        current_version: "0.2.0".to_string(),
        target_app,
        expected_bundle_id: "dev.normie.app".to_string(),
        code_sign_policy: CodeSignPolicy::Requirement(r#"identifier "dev.normie.app""#.to_string()),
        background_enabled: false,
    });

    let mut transitions = Vec::new();
    let final_state = updater.check_now_blocking(|s| transitions.push(s));

    stop.store(true, Ordering::Relaxed);
    let _ = server_handle.join();

    assert!(matches!(transitions.first(), Some(UpdateState::Checking)));
    assert!(
        transitions
            .iter()
            .any(|s| matches!(s, UpdateState::Available { version, .. } if version == "0.2.1"))
    );
    assert!(matches!(
        final_state,
        UpdateState::ManualDownload { ref version, ref url, .. }
            if version == "0.2.1" && url == download_url
    ));
}

#[test]
fn updater_state_machine_handles_up_to_date_valid_zip_and_bad_sha256() {
    let tmp = TempDir::new().expect("temp dir");
    let apps_dir = tmp.path().join("Applications");
    let build_dir = tmp.path().join("build");
    std::fs::create_dir_all(&apps_dir).unwrap();
    std::fs::create_dir_all(&build_dir).unwrap();

    let target_app = build_test_app_bundle(&apps_dir, "dev.normie.app", "0.2.0", true);
    let new_app = build_test_app_bundle(&build_dir, "dev.normie.app", "0.2.1", true);
    let zip_path = tmp.path().join("Normie-0.2.1-arm64-mac.zip");
    assert!(
        Command::new("/usr/bin/ditto")
            .args(["-ck", "--keepParent"])
            .arg(&new_app)
            .arg(&zip_path)
            .status()
            .unwrap()
            .success()
    );
    let zip_bytes = std::fs::read(&zip_path).unwrap();
    let zip_sha = sha256_file_hex(&zip_path).unwrap();
    let zip_size = zip_bytes.len() as u64;

    let mode = Arc::new(std::sync::Mutex::new("204"));
    let mode_srv = Arc::clone(&mode);

    let (base_url, stop, server_handle) = spawn_test_http_server(move |base_srv, path| {
        let cur = *mode_srv.lock().unwrap();
        if path == "/latest-mac.json" {
            match cur {
                "204" => (204, "text/plain", Vec::new()),
                "bad-hash" => (
                    200,
                    "application/json",
                    format!(
                        r#"{{"version":"0.2.1","url":"{base_srv}/Normie-0.2.1-arm64-mac.zip","sha256":"{}","size":{zip_size},"notes":"Bad hash"}}"#,
                        "0".repeat(64)
                    )
                    .into_bytes(),
                ),
                "valid" => (
                    200,
                    "application/json",
                    format!(
                        r#"{{"version":"0.2.1","url":"{base_srv}/Normie-0.2.1-arm64-mac.zip","sha256":"{zip_sha}","size":{zip_size},"notes":"Valid release"}}"#,
                    )
                    .into_bytes(),
                ),
                _ => (404, "text/plain", Vec::new()),
            }
        } else if path == "/Normie-0.2.1-arm64-mac.zip" {
            (200, "application/zip", zip_bytes.clone())
        } else {
            (404, "text/plain", Vec::new())
        }
    });

    let updater = Updater::new(UpdaterConfig {
        feed_url: format!("{base_url}/latest-mac.json"),
        current_version: "0.2.0".to_string(),
        target_app: target_app.clone(),
        expected_bundle_id: "dev.normie.app".to_string(),
        code_sign_policy: CodeSignPolicy::Requirement(r#"identifier "dev.normie.app""#.to_string()),
        background_enabled: false,
    });

    // 1. 204 No Content -> settles back to Idle.
    let s1 = updater.check_now_blocking(|_| {});
    assert_eq!(s1, UpdateState::Idle);

    // 2. Mismatched SHA-256 -> Error, leaving 0.2.0 untouched.
    *mode.lock().unwrap() = "bad-hash";
    let mut bad_transitions = Vec::new();
    let s2 = updater.check_now_blocking(|s| bad_transitions.push(s));
    assert!(matches!(s2, UpdateState::Error { .. }));
    assert!(
        bad_transitions
            .iter()
            .any(|s| matches!(s, UpdateState::Downloading { .. }))
    );
    assert_eq!(read_bundle_info(&target_app).unwrap().1, "0.2.0");

    // 3. Valid manifest & signed zip -> Checking -> Available -> Downloading -> ReadyToRestart, swapped to 0.2.1.
    *mode.lock().unwrap() = "valid";
    let mut ok_transitions = Vec::new();
    let s3 = updater.check_now_blocking(|s| ok_transitions.push(s));
    assert!(matches!(
        s3,
        UpdateState::ReadyToRestart { ref version, .. } if version == "0.2.1"
    ));
    assert!(
        ok_transitions
            .iter()
            .any(|s| matches!(s, UpdateState::Available { version, .. } if version == "0.2.1"))
    );
    assert!(
        ok_transitions
            .iter()
            .any(|s| matches!(s, UpdateState::Downloading { .. }))
    );
    assert_eq!(read_bundle_info(&target_app).unwrap().1, "0.2.1");

    stop.store(true, Ordering::Relaxed);
    let _ = server_handle.join();
}

#[test]
fn ui_update_badge_and_commands_surface_states_in_rune_headless() {
    use normie_app::app::{NormieApp, app_spec};
    use normie_app::commands::dispatch_command;
    use normie_core::config::{Appearance, ColorMode};
    use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
    use normie_core::store::Store;
    use rune::{App, Env, Key, KeyEvent, Mods};

    let tmp = TempDir::new().expect("temp dir");
    let apps_dir = tmp.path().join("Applications");
    let build_dir = tmp.path().join("build");
    std::fs::create_dir_all(&apps_dir).unwrap();
    std::fs::create_dir_all(&build_dir).unwrap();

    let target_app = build_test_app_bundle(&apps_dir, "dev.normie.app", "0.2.0", true);
    let new_app = build_test_app_bundle(&build_dir, "dev.normie.app", "0.2.1", true);
    let zip_path = tmp.path().join("Normie-0.2.1-arm64-mac.zip");
    assert!(
        Command::new("/usr/bin/ditto")
            .args(["-ck", "--keepParent"])
            .arg(&new_app)
            .arg(&zip_path)
            .status()
            .unwrap()
            .success()
    );
    let zip_bytes = std::fs::read(&zip_path).unwrap();
    let zip_sha = sha256_file_hex(&zip_path).unwrap();
    let zip_size = zip_bytes.len() as u64;

    let mode = Arc::new(std::sync::Mutex::new("204"));
    let mode_srv = Arc::clone(&mode);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("http://127.0.0.1:{port}");
    let base_srv = base_url.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let server_handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let cur = *mode_srv.lock().unwrap();
                    let (status, ct, body) = if path == "/latest-mac.json" {
                        match cur {
                            "204" => (204, "text/plain", Vec::new()),
                            "broken" => (
                                200,
                                "application/json",
                                format!(
                                    r#"{{"version":"0.2.1","url":"{base_srv}/missing.zip","sha256":"{}","size":10,"notes":"Broken"}}"#,
                                    "e".repeat(64)
                                )
                                .into_bytes(),
                            ),
                            "valid" => (
                                200,
                                "application/json",
                                format!(
                                    r#"{{"version":"0.2.1","url":"{base_srv}/Normie-0.2.1-arm64-mac.zip","sha256":"{zip_sha}","size":{zip_size},"notes":"Valid"}}"#
                                )
                                .into_bytes(),
                            ),
                            _ => (404, "text/plain", Vec::new()),
                        }
                    } else if path == "/Normie-0.2.1-arm64-mac.zip" {
                        (200, "application/zip", zip_bytes.clone())
                    } else {
                        (404, "text/plain", Vec::new())
                    };
                    let head = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let db_path = tmp.path().join("ui-updater.sqlite");
    let store = Store::open(&db_path).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    let updater = Updater::new(UpdaterConfig {
        feed_url: format!("{base_url}/latest-mac.json"),
        current_version: "0.2.0".to_string(),
        target_app: target_app.clone(),
        expected_bundle_id: "dev.normie.app".to_string(),
        code_sign_policy: CodeSignPolicy::Requirement(r#"identifier "dev.normie.app""#.to_string()),
        background_enabled: false,
    });

    let mut rt = App::new(app_spec(|| unreachable!("override")))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .unwrap()
                .with_updater(updater)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));
    rt.frame(0.0);

    // Idle state renders no update badge.
    assert!(rt.find("update-badge-ready").is_none());
    assert!(rt.find("update-badge-error").is_none());

    // 1. Check via Command Palette -> 204 returns Idle with "is the latest version" note.
    rt.key(KeyEvent {
        key: Key::Command('k'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    for ch in [
        "c", "h", "e", "c", "k", " ", "u", "p", "d", "a", "t", "e", "s",
    ] {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.update_state, UpdateState::Idle);
    assert!(
        rt.state
            .update_note
            .as_deref()
            .is_some_and(|n| n.contains("is the latest version"))
    );
    assert!(rt.find("update-note").is_some());

    // 2. Restart to Update when nothing is ready shows "No update is ready" note.
    let mut ready_handled = true;
    rt.update(|app, tx| {
        ready_handled = dispatch_command(app, "update.install", Some(tx));
    });
    assert!(!ready_handled);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state
            .update_note
            .as_deref()
            .is_some_and(|n| n.contains("No update is ready"))
    );

    // 3. Broken download -> Error state + update-badge-error node.
    *mode.lock().unwrap() = "broken";
    rt.update(|app, tx| {
        assert!(dispatch_command(app, "update.check", Some(tx)));
    });
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.update_state, UpdateState::Error { .. }));
    assert!(rt.find("update-badge-error").is_some());

    // 4. Unwritable destination -> ManualDownload state + clicking "Download update" opens URL.
    *mode.lock().unwrap() = "valid";
    std::fs::set_permissions(&apps_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let _restore = RestorePermissions {
        dir: apps_dir.clone(),
    };
    rt.update(|app, tx| {
        assert!(dispatch_command(app, "update.check", Some(tx)));
    });
    rt.frame(1.0 / 60.0);
    assert!(matches!(
        rt.state.update_state,
        UpdateState::ManualDownload { .. }
    ));
    assert!(rt.find("update-badge-manual").is_some());
    rt.try_click("update-badge-manual")
        .expect("click Download update button");
    let opened = rt.take_url_requests();
    assert_eq!(
        opened,
        vec![format!("{base_url}/Normie-0.2.1-arm64-mac.zip")]
    );

    // 5. Writable destination -> ReadyToRestart + update-badge-ready node.
    drop(_restore);
    std::fs::set_permissions(&apps_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    rt.update(|app, tx| {
        assert!(dispatch_command(app, "update.check", Some(tx)));
    });
    rt.frame(1.0 / 60.0);
    assert!(matches!(
        rt.state.update_state,
        UpdateState::ReadyToRestart { ref version, .. } if version == "0.2.1"
    ));
    assert!(rt.find("update-badge-ready").is_some());

    stop.store(true, Ordering::Relaxed);
    let _ = server_handle.join();
}
