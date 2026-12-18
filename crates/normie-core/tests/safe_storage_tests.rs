use normie_core::domain::{AccountKind, AccountStatus};
use normie_core::safe_storage::{
    AccountIdentityRecord, AccountRecord, AccountSecretPayload, ElectronAccountStatus,
    accounts_file_path, parse_account_secret, read_accounts_file, write_accounts_file,
};
#[cfg(not(target_os = "ios"))]
use normie_core::safe_storage::{
    SafeStorageError, decrypt_v10, decrypt_v10_string, derive_v10_key, encrypt_v10,
    secret_file_path, secrets_dir,
};
#[cfg(not(target_os = "ios"))]
use std::path::PathBuf;

#[cfg(not(target_os = "ios"))]
fn decode_hex(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0);
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex"))
        .collect()
}

#[cfg(not(target_os = "ios"))]
#[test]
fn decrypts_node_generated_electron_v10_oauth_ciphertext() {
    // Generated independently via Node.js `node:crypto`:
    // password = "test-master-key-1234", salt = "saltysalt", iterations = 1003, sha1, 16 bytes
    // iv = 0x20 * 16, aes-128-cbc, prefixed with "v10"
    let expected_key = decode_hex("fc9f4f3a7468b30892470bfcf23ad4d2");
    let derived = derive_v10_key(b"test-master-key-1234");
    assert_eq!(derived.as_slice(), expected_key.as_slice());

    let ct = decode_hex(
        "76313047e5923e113c4cf3e592edad0f6a7b4055165d8e3a811a75e0bd3cde97\
         0be3a08d3fc7417c68478562af92e72bcf10c8b93d3956c1f6b8a5612bb8020f\
         1303d1b543bcd2b3056f6ab4e48f3a4ca9349c",
    );
    let plain = decrypt_v10_string(b"test-master-key-1234", &ct).expect("valid v10 ciphertext");
    assert_eq!(
        plain.as_str(),
        r#"{"accessToken":"ya29.abc","refreshToken":"1//xyz","expiresAt":1700000000000}"#
    );
}

#[cfg(not(target_os = "ios"))]
#[test]
fn decrypts_node_generated_16_byte_aligned_and_password_vectors() {
    let ct16 = decode_hex("7631308062c93cd946eef374d42f0dafda7f6b8691a87822197dabf18a939ab4e9ff66");
    let plain16 = decrypt_v10_string(b"dGVzdC1rZXktMTI4", &ct16).expect("16-byte aligned");
    assert_eq!(plain16.as_str(), "0123456789abcdef");

    let ctpwd = decode_hex(
        "763130082a612bc33c9eb4fb85a849998a00de5d6a38f4df8a34cdd729722e0e\
         de0128d9e1d9e71c4c4450957db79ac3062782",
    );
    let plain_pwd = decrypt_v10_string(b"dGVzdC1rZXktMTI4", &ctpwd).expect("password vector");
    assert_eq!(
        plain_pwd.as_str(),
        r#"{"password":"app-specific-password-xyz"}"#
    );
}

#[cfg(not(target_os = "ios"))]
#[test]
fn v10_roundtrip_and_error_cases() {
    let pw = b"master-password";
    for msg in [
        b"".as_slice(),
        b"a",
        b"0123456789abcdef",
        b"longer payload with utf8 \xf0\x9f\x93\xa8 and punctuation",
    ] {
        let ct = encrypt_v10(pw, msg);
        assert!(ct.starts_with(b"v10"));
        let dec = decrypt_v10(pw, &ct).expect("round-trip");
        assert_eq!(dec.as_slice(), msg);
    }

    assert_eq!(
        decrypt_v10(pw, b"v11abcdef01234567"),
        Err(SafeStorageError::InvalidPrefix)
    );
    assert_eq!(decrypt_v10(pw, b"v1"), Err(SafeStorageError::InvalidPrefix));
    assert_eq!(
        decrypt_v10(pw, b"v10"),
        Err(SafeStorageError::InvalidCiphertextLength)
    );
    assert_eq!(
        decrypt_v10(pw, b"v10short"),
        Err(SafeStorageError::InvalidCiphertextLength)
    );

    let mut corrupted = encrypt_v10(pw, b"{\"password\":\"secret\"}");
    let last = corrupted.len() - 1;
    corrupted[last] ^= 0xff;
    assert_eq!(
        decrypt_v10(pw, &corrupted),
        Err(SafeStorageError::InvalidPadding)
    );

    let invalid_utf8_ct = encrypt_v10(pw, &[0xff, 0xfe, 0x00, 0x80]);
    assert_eq!(
        decrypt_v10_string(pw, &invalid_utf8_ct),
        Err(SafeStorageError::InvalidUtf8)
    );
}

#[cfg(not(target_os = "ios"))]
#[test]
fn resolves_secret_bin_path_with_unpadded_base64url() {
    let user_data = PathBuf::from("/tmp/normie-user-data");
    let dir = secrets_dir(&user_data);
    assert_eq!(dir, PathBuf::from("/tmp/normie-user-data/secrets"));
    assert_eq!(
        accounts_file_path(&user_data),
        PathBuf::from("/tmp/normie-user-data/accounts.json")
    );
    assert_eq!(
        secret_file_path(&dir, "gmail:me+work@example.com"),
        dir.join("Z21haWw6bWUrd29ya0BleGFtcGxlLmNvbQ.bin")
    );
    assert_eq!(
        secret_file_path(&dir, "icloud:smoke@icloud.com@imap.mail.me.com"),
        dir.join("aWNsb3VkOnNtb2tlQGljbG91ZC5jb21AaW1hcC5tYWlsLm1lLmNvbQ.bin")
    );
}

#[test]
fn reads_and_writes_electron_accounts_json_and_parses_secret_payloads() {
    let dir = std::env::temp_dir().join(format!("normie-safe-storage-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = accounts_file_path(&dir);

    assert_eq!(
        read_accounts_file(&path).unwrap(),
        Vec::<AccountRecord>::new()
    );

    let electron_json = r#"[
      {
        "id": "gmail:me@example.com",
        "kind": "gmail",
        "email": "me@example.com",
        "status": "ok",
        "identities": [{"name": "Chris", "address": "me@example.com"}]
      },
      {
        "id": "icloud:smoke@icloud.com@imap.mail.me.com",
        "kind": "imap",
        "email": "smoke@icloud.com",
        "status": "needs-sign-in",
        "settings": {
          "provider": "icloud",
          "email": "smoke@icloud.com",
          "user": "smoke@icloud.com",
          "imap": {"host": "imap.mail.me.com", "port": 993, "security": "tls"},
          "smtp": {"host": "smtp.mail.me.com", "port": 587, "security": "starttls"},
          "savesSent": false
        }
      }
    ]"#;
    std::fs::write(&path, electron_json).unwrap();

    let records = read_accounts_file(&path).unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].status, ElectronAccountStatus::Ok);
    assert_eq!(records[0].to_account().kind, AccountKind::Gmail);
    assert_eq!(records[0].to_account().status, AccountStatus::Connected);
    assert_eq!(records[0].to_account().identities.len(), 1);
    assert_eq!(records[1].status, ElectronAccountStatus::NeedsSignIn);
    assert_eq!(records[1].to_account().status, AccountStatus::NeedsSignIn);

    // Round-trip preserving Electron status ("ok" / "needs-sign-in") and IMAP settings.
    write_accounts_file(&path, &records).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains(r#""status": "ok""#));
    assert!(written.contains(r#""status": "needs-sign-in""#));
    assert!(written.contains(r#""provider": "icloud""#));
    let reloaded = read_accounts_file(&path).unwrap();
    assert_eq!(reloaded, records);

    // Verify AccountRecord::identities field shape
    assert_eq!(
        reloaded[0].identities,
        Some(vec![AccountIdentityRecord {
            name: Some("Chris".to_string()),
            address: "me@example.com".to_string()
        }])
    );

    // Secret payloads
    let oauth = parse_account_secret(
        br#"{"accessToken":"ya29.abc","refreshToken":"1//xyz","expiresAt":1700000000000}"#,
    )
    .expect("oauth secret");
    assert_eq!(
        oauth,
        AccountSecretPayload::OAuthTokenSet {
            access_token: "ya29.abc".to_string(),
            refresh_token: "1//xyz".to_string(),
            expires_at: 1_700_000_000_000,
        }
    );
    let pwd = parse_account_secret(br#"{"password":"app-password"}"#).expect("password secret");
    assert_eq!(
        pwd,
        AccountSecretPayload::Password {
            password: "app-password".to_string(),
        }
    );
    assert!(parse_account_secret(br#"{"unexpected":true}"#).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}
