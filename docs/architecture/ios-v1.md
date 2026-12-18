# Normie on iPhone Architecture & Product Spec (`iOS v1`)

Consolidated implementation spec for bringing Normie to iPhone (personal device and TestFlight beta) on top of Rust + `anomalyco/rune`, sharing `normie-core` and `normie-sync` with macOS while preserving [ADR-0002 (No server backend)](../adr/0002-no-backend.md) and [ADR-0003 (Gmail over IMAP)](../adr/0003-gmail-over-imap.md). Domain vocabulary follows [`GLOSSARY.md`](../../GLOSSARY.md).

Charted and resolved via [Normie on iPhone (iOS v1 architecture & product spec)](https://github.com/xchrisbailey/normie/issues/188).

---

## 1. Scope & Non-Goals

### In scope (iPhone v1)
- **Target**: iPhone-only, personal device and TestFlight beta.
- **Core features**: `Unified Inbox` + `Splits`, HTML `Thread` reading, triage (`Done`, `Snooze`, `Reminder`, `Labels`, delete, unread), search, and reply/compose with attachments.
- **Providers**: Gmail (iOS OAuth2), iCloud Mail (app-specific password), and generic IMAP/SMTP.
- **Background & alerts**: Opportunistic `BGAppRefreshTask` + local `UNUserNotificationCenter` notifications within ADR-0002.
- **Local state**: Self-contained on-device SQLite + Keychain; IMAP is the shared mail source of truth.

### Out of scope (deferred beyond iPhone v1)
- iPad layouts and multitasking.
- Public App Store release and review compliance.
- 1:1 desktop parity (desktop config/keymap/snippet/theme JSON editors and desktop chrome).
- Server-side APNs push relay (ruled out by ADR-0002).
- Mac ↔ iPhone local state sync (syncing `Accounts`, `Splits`, `Snooze`/`Reminder` timers, `Outbox`, or `Themes` over iCloud/CloudKit).

---

## 2. Host Architecture & Workspace Layout

### Thin Swift Xcode shell + Rune XCFramework
Normie on iPhone ships as a thin Swift Xcode app (`ios/Normie/`) hosting `RuneViewController` from Rune's `ios/RuneView` Swift package, linked against a Rust `XCFramework` built with `scripts/ios-lib`.

- **Why not standalone `scripts/ios-app`**: `BGAppRefreshTask` requires registering handlers before `application(_:didFinishLaunchingWithOptions:)` returns (owned internally by `RuneIosAppDelegate`), pinned `objc2-web-kit 0.3.2` gates `WKWebView` to macOS, and TestFlight requires `.xcarchive` / `dSYM`s / entitlements via `xcodebuild`.
- **Why `RuneViewController` over bare `RuneHostView`**: Preserves `didReceiveMemoryWarning` forwarding and `RuneIosSystemChrome` (status-bar style, home-indicator auto-hide, orientation).

### Cargo workspace changes
- **`crates/normie-core` & `crates/normie-sync`**: Shared directly with macOS (already cross-compile cleanly for `aarch64-apple-ios-sim` with bundled `rusqlite`, `ring`, `rustls-platform-verifier`, `reqwest`, `async-imap`, and `mail-send`), with 5 localized iOS fixes:
  1. `paths.rs`: Gate `Library/Application Support/normie` on `any(target_os = "macos", target_os = "ios")` and allow path injection from Swift `FileManager`.
  2. `oauth.rs` / `accounts.rs`: Make `client_secret` optional, decouple `authorization_url` from `LoopbackAuthSession`, and inject `GoogleClientConfig` instead of reading `~/.config/normie/google-oauth-client.json`.
  3. Keychain accessibility: Use `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` on iOS (see §4).
  4. `normie-core::watcher` (`notify`): Gate off on iOS (`#[cfg(not(target_os = "ios"))]` or feature flag) to avoid idle `kqueue` FDs and thread overhead.
  5. Electron `safeStorage`: Skip `.bin` fallback on iOS.
- **`crates/normie-ios`**: New thin `staticlib` + `rlib` entry crate exporting the C FFI view factory (`normie_ios_create_view`) and Swift-bridge callbacks (Reader `WKWebView`, `ASWebAuthenticationSession`, `BGAppRefreshTask`, Keychain, `PHPickerViewController`).
- **`crates/normie-app`**: Expose platform-neutral state, theme, command, and reader-HTML modules as an `rlib`, `cfg`-gating macOS-only `AppKit`, `shell`, `updater`, and `webview_macos`.

---

## 3. HTML Reader Strategy

- **Hosting**: Mount UIKit `WKWebView` inside Rune's `NativeView` (`native_view::ios::NativeViews`, `RawWindowHandle::UiKit`) via a thin Swift bridge in `ios/Normie/`, keeping the Reader inside Rune's view hierarchy and navigation stack.
- **Shared pipeline**: Reuse `normie-core`'s `html5ever` + `cssparser` sanitizer and `reader/mod.rs` document builder (message headers + sanitized HTML bodies + inline attachments in one document), adding `<meta name="viewport" content="width=device-width, initial-scale=1.0">` and mobile typography sizing.
- **Scrolling & zoom**: Keep full-pane `grow(1.0)` layout so `WKWebView.scrollView` owns vertical scroll, momentum, pinch-zoom, text selection, and link taps (passes cleanly through `RuneView`).
- **Status-bar `scrollsToTop` fix**: Set `webView.scrollView.scrollsToTop = false` so it never conflicts with `RuneView`'s `RuneIosScrollToTopView` sentinel; forward Rune's `scroll_to_top` callback to `webView.scrollView.setContentOffset(.zero, animated: true)`.
- **Overlays, privacy & appearance**: Rely on Rune's `NativeViewPlacement::Above` (modals hide `WKWebView`; non-modal overlays punch out hit-test/visual masks). Preserve desktop remote-image blocking and `Theme` + `Color Mode` CSS injection via `WKUserScript` + `WKScriptMessageHandler`.

---

## 4. Accounts, OAuth2, and Keychain

- **Gmail**: Dedicated **iOS Google OAuth client** (no `client_secret`, PKCE S256, reversed client-ID custom URL scheme in `Info.plist`) presented via Swift `ASWebAuthenticationSession` (`prefersEphemeralWebBrowserSession = false` so existing Safari Google sign-in can be reused). Inject the client ID from `Info.plist` / Xcode build settings into `GoogleClientConfig`. *(Operational note: keep the Google Cloud OAuth app out of External/Testing mode or accept 7-day refresh-token expiry during personal TestFlight.)*
- **iCloud Mail & Generic IMAP/SMTP**: Email + app-specific password (iCloud) or host/port/TLS/credentials form (generic IMAP/SMTP), reusing `normie-sync` account verification.
- **Keychain storage**: Store all OAuth tokens and IMAP/SMTP passwords in iOS Keychain with **`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`**. Do not rely on pinned `rune::credentials::apple`'s default (`WhenUnlocked`), which fails with `errSecInteractionNotAllowed` (`-25308`) during locked-device `BGAppRefreshTask` wakes.
- **Token refresh failure**: If a refresh token is revoked/expired during background refresh, mark the `Account` as needing re-auth and surface a banner on next foreground open instead of retrying in a loop.

---

## 5. Sync, Background Execution, `Outbox`, and Local Notifications

- **Foreground**: Reuse `normie-sync`'s per-`Account` IMAP `IDLE` + `CONDSTORE` + Tokio scheduler (cap Tokio `worker_threads`, e.g. 2, to keep mobile memory footprint low). Pause `IDLE` cleanly on background entry.
- **Background refresh (`BGAppRefreshTask`)**: Implement an **Inbox-first, header-only, cancellation-aware** one-shot pass inside the ~30s discretionary budget:
  1. Replay pending local triage mutations.
  2. Sync Inbox headers (`CONDSTORE` / UID delta) across `Accounts`.
  3. Process due `Snooze`, `Reminder`, and `Outbox` items.
  4. Cancel promptly on `expirationHandler`, flush SQLite state, and call `setTaskCompleted(success:)`.
  5. Re-schedule the next `BGAppRefreshTask`.
- **Background grace period**: Wrap in-flight **5-second Undo Send** (`Outbox`) and immediate triage replays in `UIApplication.beginBackgroundTask(withName:expirationHandler:)` so locking or switching apps right after tapping Send does not drop the message.
- **`Send Later` (`Outbox`)**: Best-effort on iPhone v1 — dispatched on the next `BGAppRefreshTask` or when Normie opens, with honest copy in the scheduler picker (*"Sends on next refresh or when Normie opens"*).
- **Local notifications (`UNUserNotificationCenter`)**:
  - Pre-schedule up to the **64 nearest** `Snooze` and `Reminder` alerts via `UNCalendarNotificationTrigger`, reconciled from SQLite on every mutation and sync so alerts fire on time even while suspended.
  - Fire immediate notifications (`trigger: nil`) during `BGAppRefreshTask` when new `Threads` arrive in notifying `Splits`, and update the badge via `setBadgeCount`.
  - Deep-link notification taps to the `Thread` Reader via `rune-notify`'s cold/warm-launch handler.

---

## 6. Mobile UX: Navigation, Triage, Composer, Search, and Settings

- **Safe areas & ergonomics**: Pad full-screen roots with `Cx::safe_area()`, reserve `bottom.max(cx.keyboard_inset())` for soft keyboards, and enforce `>= 44 pt` touch targets.
- **Navigation stack**:
  - Root: `Unified Inbox` / `Splits` list with pull-to-refresh and floating/bottom-right Compose button.
  - Tap `Thread` → pushes full-screen Reader with iOS edge-swipe back and a bottom triage bar (`Done`, `Snooze`, `Reply`, `More`).
- **`Split` switching**: Top horizontal pill/tab strip mirroring desktop `Split` tabs, supporting tap and horizontal swipe.
- **Row swipe triage**:
  - **Swipe right → `Done`** (green; full-swipe commits with brief Undo toast).
  - **Swipe left → `Snooze`** (amber, opens Snooze preset sheet) + secondary **`More`** (`Label`, `Delete`, mark `Unread`).
  - Haptic feedback via Rune's `UIFeedbackGenerator` on threshold cross and commit.
- **Composer & attachments**: Pure Rune `TextEdit` (plain text with `pulldown-cmark` Markdown → HTML on send; no rich-text toolbar), compact `Identity`/`From` picker, `To`/`Cc`/`Bcc` chips, and `Subject`. Attach files via Rune `Tx::pick_files` (`UIDocumentPickerViewController`) and photos via a thin Swift `PHPickerViewController` bridge.
- **Search & `Labels`**: Instant local SQLite FTS5 search first, with an explicit **"Search server"** button for remote IMAP `SEARCH` / Gmail `X-GM-RAW`. `Labels` managed via a searchable bottom sheet (multi-select for Gmail, single-move for folder-only IMAP).
- **Settings**: Lightweight mobile sheet for `Accounts` (add/remove/re-auth), `Theme` & `Color Mode` (reusing bundled `assets/themes/`), per-`Split` notification toggles, and basic `Split` ordering. *(Update `GLOSSARY.md`'s opening tagline when iOS ships.)*

---

## 7. Verification, CI, and TestFlight Pipeline

- **CI cross-compile gate**: Add `cargo check --target aarch64-apple-ios-sim -p normie-core -p normie-sync -p normie-ios` to `.github/workflows/verify.yml` (macOS runner).
- **Headless Rune viewport tests**: Drive mobile navigation, `Split` switching, swipe triage, and Composer flows through `rune::HeadlessRuntime` at iPhone dimensions (`393×852` @ 3x) with simulated safe areas and keyboard insets.
- **Simulator verification**: Build `RuneView.xcframework` (`scripts/ios-lib --target sim`) and compile `ios/Normie/` for `generic/platform=iOS Simulator`; verify `WKWebView` Reader rendering, touch scroll, and `scrollsToTop`.
- **Core/sync tests**: Keep existing `normie-core`, `normie-sync`, and `normie-tear` suites, adding tests for cancellation-aware Inbox-only refresh and 64-cap notification reconciliation.
- **TestFlight packaging**: `ios/Normie/Normie.xcodeproj` referencing `ios/RuneView` + `RuneView.xcframework`, with `UIBackgroundModes` (`fetch`), `BGTaskSchedulerPermittedIdentifiers`, `CFBundleURLTypes` (reversed iOS OAuth client ID), Keychain access group, and `PrivacyInfo.xcprivacy`. Ship via `scripts/ios-lib --target device --release` → `xcodebuild archive` → `xcodebuild -exportArchive` using stored-certificate CI signing.