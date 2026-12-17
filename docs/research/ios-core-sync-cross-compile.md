# Research: Cross-compiling `normie-core` and `normie-sync` for iOS

- **Ticket:** #189 (Map: #188 — Normie on iPhone v1)
- **Date:** 2026-12-17
- **Toolchain verified:** `rustc` / `cargo` with `aarch64-apple-ios-sim` installed and Xcode iOS 27.2 (`iphoneos27.2`) + iOS Simulator 27.2 (`iphonesimulator27.2`) SDKs present. (`aarch64-apple-ios` was not installed in `rustup` on this machine; dependency resolution was verified via `cargo tree --target aarch64-apple-ios` and primary-source inspection of every native/C/platform crate.)

## Executive Summary

**Both `normie-core` and `normie-sync` already compile and build cleanly for `aarch64-apple-ios-sim` with zero code changes** (`cargo check` and `cargo build` both exit `0`, including C/assembly compilation of bundled `libsqlite3-sys` and `ring`). The resolved dependency graph for `aarch64-apple-ios` is identical to `aarch64-apple-ios-sim`.

However, **compilation is not runtime readiness**. Five concrete runtime/platform issues require `cfg` gating or iOS-specific changes before shipping on iPhone:

1. **Bug — `normie-core::paths::resolve_user_data_dir` falls into the Linux/XDG branch on iOS** (`$HOME/.local/share/normie` instead of `$HOME/Library/Application Support/normie`).
2. **Blocker — `normie-sync::oauth` assumes Desktop OAuth**: requires a non-empty `client_secret`, couples URL construction to `LoopbackAuthSession` (`127.0.0.1:0`), and `AccountManager` calls `GoogleClientConfig::load_default()` (reads `~/.config/normie/google-oauth-client.json`) in two methods instead of using an injected config.
3. **Blocker for `BGAppRefreshTask` — Keychain accessibility in `rune::credentials::apple`**: `RuneCredentialStore` already compiles and works on iOS, but omits `kSecAttrAccessible`, defaulting to `kSecAttrAccessibleWhenUnlocked` (which returns `errSecInteractionNotAllowed` / `-25308` when the iPhone is locked during background refresh).
4. **Cleanup — `normie-core::watcher` (`notify`)**: compiles on iOS via `kqueue`, but desktop config hot-reload is unused on iOS and holds open directory FDs + a dedicated thread. Should be feature-gated or `#[cfg(not(target_os = "ios"))]`.
5. **Cleanup — Electron `safeStorage` fallback in `normie-core::credentials`**: harmlessly fails when a Keychain item is missing on iOS, but surfaces an Electron-specific `secrets/<id>.bin` error. Should skip the `.bin` fallback on iOS.

---

## Ground-Truth Build Verification

Commands run against workspace `HEAD` (isolated `--target-dir`):

| Command | Result | Notes |
| --- | --- | --- |
| `cargo check --target aarch64-apple-ios-sim -p normie-core` | Pass (`exit 0`, 6.4s) | `notify 9.0.0` automatically pulled `kqueue 1.2.1` + `kqueue-sys 1.1.2` instead of macOS `FSEvents`. |
| `cargo check --target aarch64-apple-ios-sim -p normie-sync` | Pass (`exit 0`, 13.1s) | `rustls-platform-verifier 0.7.1` pulled `security-framework 3.7.0` + `core-foundation 0.10.1`. |
| `cargo build --target aarch64-apple-ios-sim -p normie-core -p normie-sync` | Pass (`exit 0`, 7.8s) | Compiled bundled `libsqlite3-sys 0.33.0` (`sqlite3.c`) and `ring 0.17.14` C/asm objects cleanly into `.rlib`s. |
| `cargo tree --target aarch64-apple-ios -p normie-core -p normie-sync` | Identical graph | Same resolved crates/features as `aarch64-apple-ios-sim`. |

---

## Dependency Audit

| Crate (resolved version) | iOS compile | iOS runtime | Primary-source evidence & notes |
| --- | --- | --- | --- |
| `rusqlite 0.35.0` (`bundled` → `libsqlite3-sys 0.33.0`) | Clean | Works | `libsqlite3-sys/build.rs` compiles bundled `sqlite3.c` via `cc` with `-DSQLITE_THREADSAFE=1`, `-DSQLITE_ENABLE_FTS5`, `-DSQLITE_ENABLE_MEMORY_MANAGEMENT`, `-DSQLITE_DEFAULT_FOREIGN_KEYS=1`. `Store` (`crates/normie-core/src/store/actor.rs`) uses WAL mode + 2 dedicated threads (`normie-sqlite-writer`, `normie-sqlite-reader`) + 5s idle `PRAGMA shrink_memory`. Safe inside the app's private container (avoid holding WAL locks in shared App Group containers across suspension to prevent `0xdead10cc`). |
| `rustls 0.23.48` + `ring 0.17.14` + `tokio-rustls 0.26.6` | Clean | Works | `ring/build.rs` explicitly lists `APPLE_ABI = &["ios", "macos", "tvos", "visionos", "watchos"]` with `perlasm_format: "ios64"` for `aarch64`. |
| `rustls-platform-verifier 0.7.1` | Clean | Works | `src/verification/mod.rs` selects `apple.rs` under `#[cfg(target_vendor = "apple")]` (both macOS and iOS). Uses `security-framework 3.7.0` (`SecTrust::create_with_certificates`, `SecTrustEvaluateWithError`) and links `Security` + `CoreFoundation`. Used by `ImapProvider` (`crates/normie-sync/src/imap_provider.rs:120`) and `MailSendTransport` (`crates/normie-sync/src/smtp.rs:338`). |
| `reqwest 0.12.28` (`default-features = false`, `["json", "rustls-tls"]`) | Clean | Works | Because `default-features = false`, `system-proxy` / `macos-system-configuration` is **disabled** (avoiding macOS-only symbol issues on iOS). `rustls-tls` maps to `rustls-tls-webpki-roots` (`reqwest/Cargo.toml:148`), using compiled-in Mozilla roots (`webpki-roots 1.0.12`). Note: unlike `rustls-platform-verifier`, `reqwest` will not honor custom enterprise trust profiles installed in iOS Settings, which is fine for Google's public OAuth/Gmail endpoints. |
| `notify 9.0.0` | Clean | Unwanted on iOS | `notify/Cargo.toml` and `src/lib.rs:658-661` explicitly select `KqueueWatcher` (`kqueue 1.2.1` + `mio 1.2.5`) on `target_os = "ios"`. `Config::with_fsevent_latency` (`crates/normie-core/src/watcher.rs:76`) is a harmless no-op on non-FSEvents backends. Still unnecessary on iOS (see below). |
| `async-imap 0.12.0` (vendored), `mail-send 0.7.0`, `mail-builder 2.0.1`, `mail-parser 1.0.4` | Clean | Works | Pure Rust over `tokio` + `tokio-rustls`. `mail-builder` and `mail-send` use `gethostname 1.1.0` (`libc::gethostname`), which is available on iOS. |
| `tokio 1.54.1` (`rt-multi-thread`, `net`, `io-util`, `sync`, `time`) | Clean | Works | Uses `mio` (`kqueue`) on iOS. Note: consider capping `worker_threads` (e.g., 2) in the iOS runtime builder to minimize memory/thread footprint on iPhone. |
| `getrandom 0.4.4` (and `0.2.17` via `ring`) | Clean | Works | Explicit `target_os = "ios"` backend (`getrandom-0.4.4/src/backends.rs:134`). |
| `chrono 0.4.45` (`iana-time-zone 0.1.65`) | Clean | Works | `iana-time-zone/src/lib.rs` selects `tz_darwin.rs` under `#[cfg_attr(target_vendor = "apple", ...)]`. |
| Pure-Rust crates (`aes`, `cbc`, `pbkdf2`, `sha1`, `sha2`, `hmac`, `html5ever`, `cssparser`, `pulldown-cmark`, `utf7-imap`, `serde`, `serde_json`, `zeroize`, `url`) | Clean | Works | No OS dependencies. |

---

## OS-Specific Code Paths Requiring Changes or `cfg` Gating

### 1. `crates/normie-core/src/paths.rs` — Fix iOS user-data directory (Required)

Lines 52–62 currently branch only on `target_os = "macos"`:

```rust
#[cfg(target_os = "macos")]
{
    Ok(home.join("Library/Application Support/normie"))
}
#[cfg(not(target_os = "macos"))]
{
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("normie"));
    }
    Ok(home.join(".local/share/normie"))
}
```

On `target_os = "ios"`, `#[cfg(not(target_os = "macos"))]` matches, resolving to `<app-container>/.local/share/normie` instead of `<app-container>/Library/Application Support/normie`. Writing dot-directories at the iOS sandbox container root violates Apple's iOS File System Programming Guide and can fail with `EPERM` on physical devices.

**Recommendation:** Change the gate to `#[cfg(any(target_os = "macos", target_os = "ios"))]` (and allow the iOS app shell to pass `FileManager` / `NSSearchPathForDirectoriesInDomains(.applicationSupportDirectory, ...)` via `PathInputs.normie_user_data`).

### 2. `crates/normie-sync/src/oauth.rs` & `accounts.rs` — Support iOS OAuth client & `ASWebAuthenticationSession` (Required)

Three desktop-specific assumptions live in `oauth.rs` and `accounts.rs`:

1. **Mandatory `client_secret`:** `GoogleClientConfig.client_secret` is `String`, required to be non-empty in `from_json_str` (`oauth.rs:108-112`), and unconditionally sent in `token_request` (`oauth.rs:414`). Google Cloud **iOS** OAuth clients are public native clients with **no `client_secret`** (PKCE-only).
   - **Fix:** Change `client_secret` to `Option<String>` and only push `("client_secret", secret)` into the token form body when `Some(s)` and non-empty.
2. **Loopback listener (`LoopbackAuthSession`):** `LoopbackAuthSession` (`oauth.rs:274-396`) binds `127.0.0.1:0`. While `TcpListener::bind` compiles on iOS, Google rejects loopback redirect URIs for iOS OAuth client IDs (requiring the reversed-client-ID custom URL scheme `com.googleusercontent.apps.<CLIENT_ID>:/oauth2redirect/google`), and iOS suspends the app when an external browser takes focus. iOS must use `ASWebAuthenticationSession` to obtain the authorization `code`, then pass it to `exchange_code`.
   - **Fix:** Extract a standalone `authorization_url(client, redirect_uri, challenge, state, login_hint)` helper decoupled from `LoopbackAuthSession`. Keep `generate_pkce`, `generate_state`, `exchange_code`, `refresh_access_token`, `fetch_gmail_address`, and `GoogleTokenProvider` shared across macOS and iOS; gate `LoopbackAuthSession` and `sign_in_with_google` with `#[cfg(not(target_os = "ios"))]` (or keep them desktop-only).
3. **`GoogleClientConfig::load_default()` in `AccountManager`:** `load_default()` (`oauth.rs:164`) reads `NORMIE_GOOGLE_CLIENT` or `~/.config/normie/google-oauth-client.json`, which does not exist in an iOS app bundle. `AccountManager::fetch_message_raw` (`accounts.rs:990`) and `AccountManager::append_sent_copy` (`accounts.rs:1013`) call `GoogleClientConfig::load_default().ok()` internally instead of using an injected config. On iOS, this silently falls back to `StaticTokenProvider` (stale access token, no refresh) in `imap_config_for_record` (`accounts.rs:767`).
   - **Fix:** Store `google_client: Option<GoogleClientConfig>` on `AccountManager` (injected at startup from the iOS app bundle / `Info.plist`) and use it everywhere instead of `load_default()`.

### 3. Keychain & `CredentialStore` — `kSecAttrAccessible` for `BGAppRefreshTask` (Required for background sync)

`normie-core::credentials::CredentialStore` is a platform-agnostic trait (`crates/normie-core/src/credentials.rs:70`). In `normie-app`, `RuneCredentialStore` (`crates/normie-app/src/credentials.rs`) wraps `rune::credentials::Credentials::system()`.

Inspecting `rune/src/credentials/apple.rs` (pinned rev `5139366`):
- It already compiles for `#[cfg(target_vendor = "apple")]` (both macOS and iOS) and already handles iOS's `SecItemDelete` quirk (`k_match_limit_all: None` on non-macOS).
- **However**, `write_with` and `write_account_with` do **not** pass `kSecAttrAccessible` to `SecItemAdd`. On iOS, omitting `kSecAttrAccessible` defaults to `kSecAttrAccessibleWhenUnlocked`. When `BGAppRefreshTask` runs while the iPhone screen is locked, `SecItemCopyMatching` fails with `errSecInteractionNotAllowed` (`-25308`, mapped to `CredentialStoreError::Denied`).

**Recommendation:** Either add an accessibility option (`kSecAttrAccessibleAfterFirstUnlock`) to `rune::credentials` upstream, or implement an iOS-specific `CredentialStore` in the iOS app crate that sets `kSecAttrAccessibleAfterFirstUnlock` (or `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`) on `SecItemAdd`.

### 4. `crates/normie-core/src/watcher.rs` (`notify`) — Optional feature / `cfg` gate (Recommended)

`ConfigWatcher` watches `settings.json`, `splits.json`, `keymap.json`, `snippets.json`, and `themes/*.json` for external edits. On iOS, desktop config hot-reload is out of scope (#188), and starting `KqueueWatcher` would hold open directory FDs and a dedicated background thread (`normie-config-watcher`) unnecessarily.

**Recommendation:** Gate `watcher` behind an optional Cargo feature on `normie-core` (e.g., `watcher = ["dep:notify"]`, included in `default`, disabled via `default-features = false` in the iOS app crate) or `#[cfg(not(target_os = "ios"))]`.

### 5. `crates/normie-core/src/safe_storage.rs` & `credentials.rs` — Skip Electron migration on iOS (Recommended)

`AccountRecord`, `AccountSecretPayload`, `accounts.json` I/O, and `parse_account_secret` in `safe_storage.rs` are pure Rust and actively used by `normie-sync::accounts::AccountManager` on all platforms. However, the Electron `v0.1.x` `safeStorage` v10 decryption fallback in `credentials.rs::migrate_single_account` (`crates/normie-core/src/credentials.rs:256-305`) has no meaning on iOS: if a Keychain item is missing (e.g., after an iCloud device restore without Keychain), it attempts to read `<user_data_dir>/secrets/<id>.bin` and records an Electron-specific error reason.

**Recommendation:** On `#[cfg(target_os = "ios")]`, return `AccountMigrationOutcome::NeedsSignIn { reason: "missing Keychain credential".into() }` directly when the native Keychain lookup returns `Ok(None)`, bypassing the `.bin` / `ELECTRON_SAFE_STORAGE_SERVICE` fallback.

---

## Bonus: Background Refresh Readiness in `normie-sync`

`SyncEngine::sync_once()` (`crates/normie-sync/src/sync_engine.rs:564`) already exists as a one-shot async sync entry point independent of `spawn_live()` (which starts IMAP IDLE + periodic polling). This fits `BGAppRefreshTask`'s ~30-second execution budget directly without needing a separate sync path.