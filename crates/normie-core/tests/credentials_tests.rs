use normie_core::credentials::{
    AccountMigrationOutcome, CredentialStore, InMemoryCredentialStore, account_service_name,
    load_and_migrate_accounts, migrate_electron_credentials,
};
use normie_core::domain::AccountKind;
use normie_core::safe_storage::{
    AccountRecord, ELECTRON_SAFE_STORAGE_ACCOUNT, ELECTRON_SAFE_STORAGE_ALT_SERVICE,
    ELECTRON_SAFE_STORAGE_KEY_ACCOUNT, ELECTRON_SAFE_STORAGE_SERVICE, ElectronAccountStatus,
    encrypt_v10, read_accounts_file, secret_file_path, secrets_dir, write_accounts_file,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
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
fn migrates_electron_secrets_to_native_store_and_preserves_bin_files() {
    let dir = TempDir::new("normie-cred-mig");
    let secrets = secrets_dir(&dir.0);
    std::fs::create_dir_all(&secrets).unwrap();

    let master_pw = b"electron-safe-storage-pw";
    let gmail_id = "gmail:chris@example.com";
    let imap_id = "icloud:chris@icloud.com@imap.mail.me.com";

    let gmail_secret =
        br#"{"accessToken":"ya29.1","refreshToken":"1//ref","expiresAt":1800000000000}"#;
    let imap_secret = br#"{"password":"app-specific-password"}"#;

    let gmail_bin = secret_file_path(&secrets, gmail_id);
    let imap_bin = secret_file_path(&secrets, imap_id);
    let gmail_ct = encrypt_v10(master_pw, gmail_secret);
    let imap_ct = encrypt_v10(master_pw, imap_secret);
    std::fs::write(&gmail_bin, &gmail_ct).unwrap();
    std::fs::write(&imap_bin, &imap_ct).unwrap();

    let mut accounts = vec![
        AccountRecord {
            id: gmail_id.to_string(),
            kind: AccountKind::Gmail,
            email: "chris@example.com".to_string(),
            status: ElectronAccountStatus::Ok,
            identities: None,
            settings: None,
        },
        AccountRecord {
            id: imap_id.to_string(),
            kind: AccountKind::Imap,
            email: "chris@icloud.com".to_string(),
            status: ElectronAccountStatus::Ok,
            identities: None,
            settings: Some(serde_json::json!({"provider": "icloud"})),
        },
    ];

    let store = InMemoryCredentialStore::new();
    store
        .write(
            ELECTRON_SAFE_STORAGE_SERVICE,
            ELECTRON_SAFE_STORAGE_ACCOUNT,
            master_pw,
        )
        .unwrap();

    let report = migrate_electron_credentials(&dir.0, &mut accounts, &store);
    assert_eq!(report.migrated_count(), 2);
    assert_eq!(report.needs_sign_in_count(), 0);
    assert!(!report.accounts_updated);
    assert_eq!(accounts[0].status, ElectronAccountStatus::Ok);
    assert_eq!(accounts[1].status, ElectronAccountStatus::Ok);

    // Native Keychain items were written under dev.normie.app.account.<id>.
    let migrated_gmail = store
        .read(&account_service_name(gmail_id))
        .unwrap()
        .expect("gmail credential migrated");
    assert_eq!(migrated_gmail.account, gmail_id);
    assert_eq!(migrated_gmail.secret(), gmail_secret);

    let migrated_imap = store
        .read(&account_service_name(imap_id))
        .unwrap()
        .expect("imap credential migrated");
    assert_eq!(migrated_imap.account, imap_id);
    assert_eq!(migrated_imap.secret(), imap_secret);

    // Existing .bin files remain untouched on disk for v0.1.x downgrade safety.
    assert_eq!(std::fs::read(&gmail_bin).unwrap(), gmail_ct);
    assert_eq!(std::fs::read(&imap_bin).unwrap(), imap_ct);

    // Second launch skips already-migrated accounts even if master key is absent.
    store.delete(ELECTRON_SAFE_STORAGE_SERVICE).unwrap();
    let second = migrate_electron_credentials(&dir.0, &mut accounts, &store);
    assert_eq!(second.migrated_count(), 0);
    assert_eq!(
        second.entries[0].outcome,
        AccountMigrationOutcome::AlreadyPresent
    );
    assert_eq!(
        second.entries[1].outcome,
        AccountMigrationOutcome::AlreadyPresent
    );
}

#[test]
fn failed_decryption_marks_affected_account_needs_sign_in_without_crashing() {
    let dir = TempDir::new("normie-cred-fail");
    let secrets = secrets_dir(&dir.0);
    std::fs::create_dir_all(&secrets).unwrap();

    let master_pw = b"correct-master-pw";
    let good_id = "gmail:good@example.com";
    let corrupt_id = "icloud:bad@icloud.com@imap.mail.me.com";
    let missing_id = "gmail:missing@example.com";

    std::fs::write(
        secret_file_path(&secrets, good_id),
        encrypt_v10(
            master_pw,
            br#"{"accessToken":"tok","refreshToken":"ref","expiresAt":1800000000000}"#,
        ),
    )
    .unwrap();
    let corrupt_bin = secret_file_path(&secrets, corrupt_id);
    std::fs::write(&corrupt_bin, b"not-v10-garbage").unwrap();

    let accounts_path = dir.0.join("accounts.json");
    write_accounts_file(
        &accounts_path,
        &[
            AccountRecord {
                id: good_id.to_string(),
                kind: AccountKind::Gmail,
                email: "good@example.com".to_string(),
                status: ElectronAccountStatus::Ok,
                identities: None,
                settings: None,
            },
            AccountRecord {
                id: corrupt_id.to_string(),
                kind: AccountKind::Imap,
                email: "bad@icloud.com".to_string(),
                status: ElectronAccountStatus::Ok,
                identities: None,
                settings: Some(serde_json::json!({"provider": "icloud"})),
            },
            AccountRecord {
                id: missing_id.to_string(),
                kind: AccountKind::Gmail,
                email: "missing@example.com".to_string(),
                status: ElectronAccountStatus::Ok,
                identities: None,
                settings: None,
            },
        ],
    )
    .unwrap();

    let store = InMemoryCredentialStore::new();
    store
        .write(
            ELECTRON_SAFE_STORAGE_SERVICE,
            ELECTRON_SAFE_STORAGE_ACCOUNT,
            master_pw,
        )
        .unwrap();

    let (accounts, report) = load_and_migrate_accounts(&dir.0, &store).unwrap();
    assert_eq!(report.migrated_count(), 1);
    assert_eq!(report.needs_sign_in_count(), 2);
    assert!(report.accounts_updated);
    assert_eq!(accounts[0].status, ElectronAccountStatus::Ok);
    assert_eq!(accounts[1].status, ElectronAccountStatus::NeedsSignIn);
    assert_eq!(accounts[2].status, ElectronAccountStatus::NeedsSignIn);
    assert!(report.error_for(corrupt_id).is_some());
    assert!(report.error_for(missing_id).is_some());

    // Persisted accounts.json reflects needs-sign-in while preserving settings & .bin file.
    let reloaded = read_accounts_file(&accounts_path).unwrap();
    assert_eq!(reloaded[0].status, ElectronAccountStatus::Ok);
    assert_eq!(reloaded[1].status, ElectronAccountStatus::NeedsSignIn);
    assert!(reloaded[1].settings.is_some());
    assert_eq!(reloaded[2].status, ElectronAccountStatus::NeedsSignIn);
    assert_eq!(std::fs::read(&corrupt_bin).unwrap(), b"not-v10-garbage");
    assert!(
        store
            .read(&account_service_name(corrupt_id))
            .unwrap()
            .is_none()
    );
}

#[test]
fn missing_or_wrong_master_key_marks_accounts_needs_sign_in_and_skips_fake() {
    let dir = TempDir::new("normie-cred-nokey");
    let secrets = secrets_dir(&dir.0);
    std::fs::create_dir_all(&secrets).unwrap();

    let gmail_id = "gmail:chris@example.com";
    let bin_path = secret_file_path(&secrets, gmail_id);
    std::fs::write(
        &bin_path,
        encrypt_v10(
            b"real-master-pw",
            br#"{"accessToken":"tok","refreshToken":"ref","expiresAt":1800000000000}"#,
        ),
    )
    .unwrap();

    let mut accounts = vec![
        AccountRecord {
            id: "fake:me@example.com".to_string(),
            kind: AccountKind::Fake,
            email: "me@example.com".to_string(),
            status: ElectronAccountStatus::Ok,
            identities: None,
            settings: None,
        },
        AccountRecord {
            id: gmail_id.to_string(),
            kind: AccountKind::Gmail,
            email: "chris@example.com".to_string(),
            status: ElectronAccountStatus::Ok,
            identities: None,
            settings: None,
        },
    ];

    // Case 1: missing master key
    let empty_store = InMemoryCredentialStore::new();
    let report = migrate_electron_credentials(&dir.0, &mut accounts, &empty_store);
    assert_eq!(
        report.entries[0].outcome,
        AccountMigrationOutcome::SkippedFake
    );
    assert_eq!(accounts[0].status, ElectronAccountStatus::Ok);
    assert_eq!(accounts[1].status, ElectronAccountStatus::NeedsSignIn);
    assert!(report.error_for(gmail_id).is_some());

    // Case 2: wrong master password
    accounts[1].status = ElectronAccountStatus::Ok;
    let wrong_key_store = InMemoryCredentialStore::new();
    wrong_key_store
        .write(
            ELECTRON_SAFE_STORAGE_SERVICE,
            ELECTRON_SAFE_STORAGE_ACCOUNT,
            b"wrong-master-pw",
        )
        .unwrap();
    let report2 = migrate_electron_credentials(&dir.0, &mut accounts, &wrong_key_store);
    assert_eq!(accounts[1].status, ElectronAccountStatus::NeedsSignIn);
    assert!(report2.error_for(gmail_id).is_some());
}

#[test]
fn migrates_electron_credentials_with_real_os_crypt_normie_key_account_and_alt_service() {
    let dir = TempDir::new("normie-key");
    let secrets = secrets_dir(&dir.0);
    std::fs::create_dir_all(&secrets).unwrap();
    let master_pw = b"real-electron-keychain-secret";
    let gmail_id = "gmail:chris@ghostly.io";
    let gmail_secret =
        br#"{"accessToken":"tok-real","refreshToken":"ref-real","expiresAt":1800000000000}"#;
    std::fs::write(
        secret_file_path(&secrets, gmail_id),
        encrypt_v10(master_pw, gmail_secret),
    )
    .unwrap();

    // 1. Primary macOS Keychain format: service "normie Safe Storage", account "normie Key"
    let mut accounts = vec![AccountRecord {
        id: gmail_id.to_string(),
        kind: AccountKind::Gmail,
        email: "chris@ghostly.io".to_string(),
        status: ElectronAccountStatus::Ok,
        identities: None,
        settings: None,
    }];
    let store = InMemoryCredentialStore::new();
    store
        .write(
            ELECTRON_SAFE_STORAGE_SERVICE,
            ELECTRON_SAFE_STORAGE_KEY_ACCOUNT,
            master_pw,
        )
        .unwrap();
    let report = migrate_electron_credentials(&dir.0, &mut accounts, &store);
    assert_eq!(report.migrated_count(), 1);
    assert_eq!(report.needs_sign_in_count(), 0);
    assert_eq!(
        store
            .read(&account_service_name(gmail_id))
            .unwrap()
            .unwrap()
            .secret(),
        gmail_secret
    );

    // 2. Fallback packaged service "Normie Safe Storage" + "Normie Key"
    let alt_store = InMemoryCredentialStore::new();
    alt_store
        .write(ELECTRON_SAFE_STORAGE_ALT_SERVICE, "Normie Key", master_pw)
        .unwrap();
    let alt_report = migrate_electron_credentials(&dir.0, &mut accounts, &alt_store);
    assert_eq!(alt_report.migrated_count(), 1);
    assert_eq!(alt_report.needs_sign_in_count(), 0);

    // 3. Unrelated account name still rejected
    let bad_store = InMemoryCredentialStore::new();
    bad_store
        .write(ELECTRON_SAFE_STORAGE_SERVICE, "other-app", master_pw)
        .unwrap();
    let bad_report = migrate_electron_credentials(&dir.0, &mut accounts, &bad_store);
    assert_eq!(bad_report.migrated_count(), 0);
    assert_eq!(bad_report.needs_sign_in_count(), 1);
    assert!(
        bad_report
            .error_for(gmail_id)
            .unwrap()
            .contains("unexpected Keychain account `other-app`")
    );
}
