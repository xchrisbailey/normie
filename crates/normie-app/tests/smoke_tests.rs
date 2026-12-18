use normie_app::app::{NormieApp, app_spec};
#[cfg(not(target_os = "ios"))]
use normie_app::credentials::{RuneCredentialStore, load_startup_accounts};
use normie_app::smoke;
use normie_core::config::{Appearance, ColorMode};
#[cfg(not(target_os = "ios"))]
use normie_core::credentials::{CredentialStore, account_service_name};
#[cfg(not(target_os = "ios"))]
use normie_core::domain::AccountStatus;
#[cfg(not(target_os = "ios"))]
use normie_core::safe_storage::{
    ELECTRON_SAFE_STORAGE_ACCOUNT, ELECTRON_SAFE_STORAGE_SERVICE, encrypt_v10, secret_file_path,
    secrets_dir,
};
use normie_core::store::Store;
use normie_sync::sync_engine::AccountSyncStatus;
use rune::{App, Env};

#[test]
fn rune_headless_smoke_suite_passes() {
    smoke::run_smoke_suite().expect("rune-headless smoke suite should pass");
}

#[test]
fn mobile_inbox_renders_at_iphone_dimensions_with_safe_area() {
    smoke::verify_mobile_inbox_smoke().expect("mobile inbox smoke should pass");
}

#[cfg(not(target_os = "ios"))]
#[test]
fn startup_accounts_migration_uses_rune_credential_store_without_crashing() {
    let dir = std::env::temp_dir().join(format!("normie-app-startup-mig-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let secrets = secrets_dir(&dir);
    std::fs::create_dir_all(&secrets).unwrap();

    let master_pw = b"rune-startup-test-pw";
    let ok_id = "gmail:ok@example.com";
    let bad_id = "icloud:bad@icloud.com@imap.mail.me.com";

    std::fs::write(
        secret_file_path(&secrets, ok_id),
        encrypt_v10(
            master_pw,
            br#"{"accessToken":"ya29.ok","refreshToken":"1//ok","expiresAt":1800000000000}"#,
        ),
    )
    .unwrap();
    std::fs::write(secret_file_path(&secrets, bad_id), b"corrupt").unwrap();

    std::fs::write(
        dir.join("accounts.json"),
        r#"[
          {"id":"gmail:ok@example.com","kind":"gmail","email":"ok@example.com","status":"ok"},
          {"id":"icloud:bad@icloud.com@imap.mail.me.com","kind":"imap","email":"bad@icloud.com","status":"ok","settings":{"provider":"icloud"}}
        ]"#,
    )
    .unwrap();

    let store = RuneCredentialStore::memory();
    assert!(!store.is_persistent());
    store
        .write(
            ELECTRON_SAFE_STORAGE_SERVICE,
            ELECTRON_SAFE_STORAGE_ACCOUNT,
            master_pw,
        )
        .unwrap();

    let startup = load_startup_accounts(&dir, &store);
    assert_eq!(startup.accounts.len(), 2);
    assert_eq!(startup.accounts[0].status, AccountStatus::Connected);
    assert_eq!(startup.accounts[1].status, AccountStatus::NeedsSignIn);
    assert!(startup.sign_in_errors.contains_key(bad_id));
    assert!(store.read(&account_service_name(ok_id)).unwrap().is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sync_badge_reflects_syncing_idle_and_error_states_and_refreshes_inbox() {
    let dir = std::env::temp_dir().join(format!("normie-app-sync-badge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("normie.sqlite");
    let store = Store::open(&db).unwrap();
    let store_writer = store.clone();

    let app = App::new(app_spec(|| unreachable!()));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("load NormieApp")
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    assert!(rt.find("sync-badge").is_some());
    assert_eq!(rt.state.sync_status(), AccountSyncStatus::Idle);
    assert!(rt.accessibility_json().to_string().contains("Synced"));

    handle.update(|state, _| {
        state.set_sync_status("gmail:me@example.com", AccountSyncStatus::Syncing);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sync_status(), AccountSyncStatus::Syncing);
    assert!(rt.accessibility_json().to_string().contains("Syncing"));

    handle.update(|state, _| {
        state.set_sync_status(
            "gmail:me@example.com",
            AccountSyncStatus::Error("connection reset".to_string()),
        );
    });
    rt.frame(1.0 / 60.0);
    assert!(matches!(
        rt.state.sync_status(),
        AccountSyncStatus::Error(_)
    ));
    assert!(
        rt.accessibility_json()
            .to_string()
            .contains("connection reset")
    );

    // Seed fake store after launch and verify refresh_inbox via AppHandle::update picks up rows.
    normie_core::fake::seed_fake_store_if_empty(
        &store_writer,
        normie_core::fake::FakeSeedOptions::default(),
    )
    .unwrap();
    assert_eq!(rt.state.rows.len(), 0);
    handle.update(|state, _| {
        let count = state.refresh_inbox().unwrap();
        assert!(count >= 10);
        state.set_sync_status("gmail:me@example.com", AccountSyncStatus::Idle);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.rows.len() >= 10);
    assert!(rt.find("inbox-scroll").is_some());

    drop(rt);
    let _ = std::fs::remove_dir_all(&dir);
}
