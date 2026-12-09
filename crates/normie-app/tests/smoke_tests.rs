use normie_app::credentials::{RuneCredentialStore, load_startup_accounts};
use normie_app::smoke;
use normie_core::credentials::{CredentialStore, account_service_name};
use normie_core::domain::AccountStatus;
use normie_core::safe_storage::{
    ELECTRON_SAFE_STORAGE_ACCOUNT, ELECTRON_SAFE_STORAGE_SERVICE, encrypt_v10, secret_file_path,
    secrets_dir,
};

#[test]
fn rune_headless_smoke_suite_passes() {
    smoke::run_smoke_suite().expect("rune-headless smoke suite should pass");
}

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
