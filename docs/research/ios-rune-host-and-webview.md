# Rune iOS Host Options and `NativeView` `WKWebView` Support

**Ticket:** [#190](https://github.com/xchrisbailey/normie/issues/190) (Map: [#188](https://github.com/xchrisbailey/normie/issues/188))  
**Pinned Rune commit:** `5139366a59856140d5703463abc706679560d013` (`Cargo.toml`)  
**Date:** 2026-12-17

## Recommendation

**Use `scripts/ios-lib` (XCFramework) + `ios/RuneView` embedded in a thin SwiftUI/UIKit Xcode shell** (`ios/Normie/`), rather than Rune's `scripts/ios-app` standalone Rust binary path.

Three concrete primary-source constraints drive this choice:

1. **`BGAppRefreshTask` registration requires owning `didFinishLaunchingWithOptions:`** — in `scripts/ios-app`, Rune owns `RuneIosAppDelegate` and its `application:didFinishLaunchingWithOptions:` implementation cannot be overridden (`crates/rune/src/platform/ios/host.rs`).
2. **`objc2-web-kit 0.3.2` (pinned in `Cargo.lock`) gates `WKWebView` to `target_os = "macos"`** — hosting UIKit `WKWebView` in a thin Swift bridge inside the Xcode shell gives compile-time type safety for `WKWebView`, `ASWebAuthenticationSession`, and `BGAppRefreshTask` without raw Objective-C runtime boilerplate.
3. **TestFlight distribution** requires `.xcarchive` generation, `dSYM`s, entitlements (`keychain-access-groups`, `UIBackgroundModes`, `BGTaskSchedulerPermittedIdentifiers`, URL schemes), and `xcodebuild -exportArchive` — none of which `scripts/ios-app` produces.

---

## 1. Host Path Comparison: `scripts/ios-app` vs. `scripts/ios-lib` + `ios/RuneView`

| Dimension | `scripts/ios-app` (Standalone Rust binary) | `scripts/ios-lib` + `ios/RuneView` (XCFramework + Xcode shell) |
|---|---|---|
| **Entry point** | `rune::run` / `App::run` calls `UIApplicationMain` with `RuneIosAppDelegate` + `RuneIosSceneDelegate` (`crates/rune/src/platform/ios/host.rs`, `host/native/scene.rs`). | Rust crate (`crate-type = ["staticlib", "rlib"]`) exports a C factory returning `rune::ios::view_app(app())` (`+1` retained `RuneView *`). Swift wraps it in `RuneHostView` (SwiftUI) or `RuneViewController` (UIKit) (`ios/RuneView/Sources/RuneView/`). |
| **Lifecycle & keyboard** | Handled internally by `RuneIosAppDelegate` / `RuneIosSceneDelegate` and `RuneView`. | `RuneHostView` observes `scenePhase` (pause on `.background`, resume on `.active`) and `UIResponder.keyboardWillChangeFrameNotification` -> `rune_ios_view_set_keyboard_inset`; `RuneViewController` also bridges `didReceiveMemoryWarning` and `RuneIosSystemChrome` (`RuneViewController.swift`). |
| **AppDelegate ownership** | Owned by Rune (`RuneIosAppDelegate`). `app_delegate_class()` lets callers `class_addMethod` *only* for selectors Rune does not already implement; `application:didFinishLaunchingWithOptions:` is owned by Rune (`host.rs:398–415`). | Owned by Normie's Swift `AppDelegate` / `@UIApplicationDelegateAdaptor`. Full control over launch sequence, `BGTaskScheduler` registration, URL schemes (`RuneViewHandle.openURL(_:)`), and scene delegates. |
| **C FFI surface** | None required. | Built-in `CRuneView` exports `rune_ios_view_{wake,pause,resume,set_keyboard_inset,memory_warning,scroll_to_top,system_chrome,destroy}` and `rune_ios_open_url` (`crates/rune/src/platform/ios/ffi.rs`, `ios/RuneView/Sources/CRuneView/include/RuneView.h`). |
| **Build artifact** | Assembles `<Name>.app` and zips `Payload/<Name>.app` into a `.ipa` via `codesign` + `zip` (`scripts/ios-app`). No `.xcarchive`, no `dSYM`s. | `scripts/ios-lib` compiles `aarch64-apple-ios` (+ `aarch64-apple-ios-sim`) into `RuneView.xcframework` via `xcodebuild -create-xcframework` (`scripts/ios-lib`). Xcode project archives, signs, and exports via `xcodebuild archive` / `-exportArchive`. |
| **Best fit** | Quick simulator demos (`examples/ios-hello`) with zero iOS-only SDK needs. | Production / TestFlight iOS apps using `WKWebView`, `ASWebAuthenticationSession`, `BGAppRefreshTask`, and standard Xcode signing. |

**Note on `RuneViewController` vs. `RuneHostView`:** `RuneViewController` (`ios/RuneView/Sources/RuneView/RuneViewController.swift`) additionally forwards `didReceiveMemoryWarning` (`handle.memoryWarning()`) and syncs status-bar style, home-indicator auto-hide, orientation mask, and deferred system gesture edges (`rune_ios_view_system_chrome`), whereas `RuneHostView` (`RuneHostView.swift`) only wires `scenePhase` and keyboard insets. For Normie, either a thin UIKit `SceneDelegate` hosting `RuneViewController` directly or a SwiftUI shell wrapping `RuneViewController` via `UIViewControllerRepresentable` gets full system-chrome and memory-warning fidelity.

---

## 2. Hosting UIKit `WKWebView` via Rune's `NativeView`

### How Rune's iOS `NativeView` works

In `crates/rune/src/native_view/ios/mod.rs` (synced every drawn frame from `crates/rune/src/platform/ios/view/step.rs:640`):

- Each `NativeView` allocates an outer `RuneIosNativeViewClip` (`UIView`, `clipsToBounds = YES`) and an inner `RuneIosNativeViewContainer` (`UIView`) exposed through `HasWindowHandle` as `RawWindowHandle::UiKit(UiKitWindowHandle)` (`mod.rs:344–356`).
- All visible slots mount inside a transparent `RuneIosNativeViewHost` subview of `RuneView`, updated inside an action-disabled `CATransaction` (`setDisableActions: YES`) so frame updates never implicitly animate.
- Direct subviews added to `RuneIosNativeViewContainer` are automatically resized to fill the container's `bounds` in both `didAddSubview:` and `layoutSubviews` (`AUTORESIZE_WIDTH_HEIGHT = 18`, `mod.rs:101–150`).
- **Placement:** `NativeView::under_supported()` is `false` on iOS (`crates/rune/src/native_view/mod.rs:254–257`); iOS only supports `NativeViewPlacement::Above`. Modals hide the native view (`El::modal`), and non-modal overlays above it punch out both visual and hit-test regions via `CAShapeLayer` mask + `clip_hit_test` (`mod.rs:191–207`, `399–404`).

### Feature-by-feature verification for Normie's HTML Reader

Comparing `crates/normie-app/src/reader/webview_macos.rs` and `crates/normie-app/src/reader/mod.rs` against Rune's iOS implementation:

1. **Touch scroll & pinch-zoom — works out of the box.**
   - `RuneIosNativeViewHost`, `RuneIosNativeViewClip`, and `RuneIosNativeViewContainer` all use `passthrough_hit_test` (`hit == this ? nil : hit`, `native_view/ios/mod.rs:79–96`), so touches inside `WKWebView` route directly to `WKWebView`'s internal `UIScrollView`.
   - `RuneView`'s trackpad gesture recognizers (`UIPanGestureRecognizer`, `UIPinchGestureRecognizer`, `UIRotationGestureRecognizer`) use `RuneIosTrackpadDelegate`, which unconditionally returns `NO` from `gestureRecognizer:shouldReceiveTouch:` and `shouldReceivePress:` (`crates/rune/src/platform/ios/view/trackpad.rs:278–293`). Direct finger scroll, momentum, pinch-zoom, long-press text selection, and link taps are never intercepted by `RuneView`.
   - **Gotcha — status-bar `scrollsToTop` conflict:** `RuneView` attaches a 1 pt transparent `RuneIosScrollToTopView` (`UIScrollView` with `scrollsToTop = YES`) in `crates/rune/src/platform/ios/view/top.rs:155–222`. `WKWebView.scrollView` also defaults to `scrollsToTop = YES`. On iOS, UIKit ignores status-bar taps whenever **more than one** visible `UIScrollView` in the key window has `scrollsToTop == YES`. Normie must set `webView.scrollView.scrollsToTop = false` on the hosted `WKWebView` (and optionally forward Rune's `scroll_to_top` callback to `webView.scrollView.setContentOffset(.zero, animated: true)`), or disable `scrollsToTop` on one of the two while the Reader is open.

2. **Dynamic height vs. full-pane fill — keep full-pane fill.**
   - `crates/normie-app/src/ui/reader.rs:395–405` already gives `El::native_view(&state.reader_host.native_view)` `grow(1.0)` and renders message headers + HTML bodies + attachments inside one `WKWebView` document (`reader/mod.rs:257–377`).
   - Keeping `WKWebView` full-pane and letting `WKWebView.scrollView` own vertical scrolling matches UIKit best practices (avoids unbounded WebKit tile/backing-store memory on long threads and avoids JS `ResizeObserver` layout feedback loops).
   - Add `<meta name="viewport" content="width=device-width, initial-scale=1.0">` to `build_reader_html` on iOS (absent today in `reader/mod.rs:277`) so HTML emails don't render zoomed-out at 980 px desktop viewport width, while still permitting pinch-zoom (do **not** set `maximum-scale=1` or `user-scalable=no`).

3. **Dark mode — works with one UIKit background tweak.**
   - Rune propagates `traitCollectionDidChange:` into `Cx::system_dark()` (`IOS.md`, `platform/ios/view/uiview.rs`). `ReaderHost::sync_document` keys reloads on `LoadedKey.dark` (`reader/mod.rs:495–501`), and `build_reader_html` emits `:root { color-scheme: dark|light; }` and `background: {ground}`.
   - **Difference from macOS:** `webview_macos.rs:258–259` uses AppKit KVC `setValue:NO forKey:@"drawsBackground"` to avoid white flashes before HTML paints. `drawsBackground` does not exist on iOS `WKWebView`; instead set `webView.isOpaque = false`, `webView.backgroundColor = .clear`, and `webView.scrollView.backgroundColor = .clear`.

4. **JS message bridge & security hardening — full API parity on iOS 15+.**
   - All security primitives used in `webview_macos.rs` are available identically on iOS 15+:
     - `WKWebpagePreferences.allowsContentJavaScript = false` (iOS 14+)
     - `WKWebsiteDataStore.nonPersistent()`
     - `WKContentWorld.defaultClientWorld` (iOS 14+)
     - `WKUserScript` injected at `.atDocumentEnd` into `.defaultClientWorld`
     - `WKScriptMessageHandler` (`normie`) added/removed with `contentWorld: .defaultClientWorld`
     - `WKNavigationDelegate` (`decidePolicyFor navigationAction:`) and `WKUIDelegate` (`createWebViewWith:`) enforcing `classify_navigation_url`
   - `USER_BRIDGE_JS` (`reader/mod.rs:144–223`) works unchanged for Shadow DOM mounting (`<template class="msg-html-template">`) and attachment button clicks (`[data-attachment="open|save:<msgId>:<index>"]`). On iPhone, tapping `Save` / `Open` can trigger `UIActivityViewController` / `QLPreviewController` from the Swift shell.

5. **Focus & hardware keyboard — no `NSEvent` monitor needed.**
   - `crates/rune/src/native_view/ios/focus.rs` implements hardware-keyboard `Tab`/`Shift+Tab` exit (`container_presses_began`) and deferred `reclaim()` (`becomeFirstResponder` on `RuneView` when hidden or inert).
   - Unlike macOS (`webview_macos.rs:265–297`), iOS has no `NSEvent::addLocalMonitorForEventsMatchingMask`; touch navigation uses explicit UI controls, and hardware-keyboard `Escape` / shortcuts still flow through `USER_BRIDGE_JS` `keydown` -> `webkit.messageHandlers.normie`.
   - `resign_focus()` on iOS simplifies to calling `webView.resignFirstResponder()` (or `endEditing(true)` on the container) when an overlay opens or Reader closes.

6. **`objc2-web-kit` + `objc2-ui-kit` bindings — blocker in pinned `objc2-web-kit 0.3.2`.**
   - In Normie's pinned `objc2-web-kit 0.3.2` (`Cargo.lock`), `WKWebView` itself and all `WKNavigationDelegate` / `WKUIDelegate` / `WKScriptMessage` methods referencing `WKWebView` are gated to macOS only (`src/generated/WKWebView.rs:112–114`):
     ```rust
     #[cfg(feature = "objc2-app-kit")]
     #[cfg(target_os = "macos")]
     pub struct WKWebView;
     ```
   - Thus `webview_macos.rs` cannot simply swap `objc2-app-kit` for `objc2-ui-kit` on `objc2-web-kit 0.3.2`.
   - **Recommended bridge design (with `scripts/ios-lib` + Xcode shell):** Implement `NormieReaderWebView.swift` (~150 lines) in the Xcode shell using first-party `WebKit` + `UIKit`. Rust passes the `UIView *` obtained from `NativeView::window_handle()` (`RawWindowHandle::UiKit(h) => h.ui_view.as_ptr()`) and HTML strings to Swift via a small C ABI (`normie_ios_webview_{attach,load_html,scroll_page,resign_focus,destroy}`), and Swift forwards `normie` script messages and external URLs back into Rust via `AppHandle` + `RuneViewHandle.wake()`. This eliminates all untyped `msg_send!` / ObjC class-registration code on iOS.

---

## 3. Wiring iOS-Only Frameworks

| Framework / Capability | Already in Rune? | `scripts/ios-app` fit | `scripts/ios-lib` + Xcode shell fit |
|---|---|---|---|
| **`ASWebAuthenticationSession`** (Gmail iOS OAuth, replacing desktop loopback `TcpListener` in `crates/normie-sync/src/oauth.rs`) | No. Rune only provides `Tx::open_url` (`UIApplication.openURL`) and `App::on_open_url` (`platform/ios/links.rs`). | Hard: must dynamically register an `NSObject` conforming to `ASWebAuthenticationPresentationContextProviding` returning the key `UIWindow`, link `AuthenticationServices.framework`, and manage ObjC completion blocks in Rust. | Clean: ~30 lines of Swift (`ASWebAuthenticationSession` + `UIWindow` anchor), passing the callback URL / auth code back to Rust over C FFI for PKCE token exchange in `normie-sync`. |
| **`BGAppRefreshTask`** (periodic background IMAP sync) | **No.** `crates/rune/src/platform/ios/view/bg_task.rs` only wraps short `UIApplication.beginBackgroundTask` assertions for `UIBackgroundModes: audio` — it does not touch `BackgroundTasks.framework`. | **Blocked:** Apple requires `BGTaskScheduler.shared.register(forTaskWithIdentifier:using:launchHandler:)` to run before `application:didFinishLaunchingWithOptions:` returns. Rune owns `RuneIosAppDelegate` and its `didFinishLaunchingWithOptions:` selector (`platform/ios/host.rs:398–415`), so app code cannot hook it cleanly. | Clean: Swift `AppDelegate.application(_:didFinishLaunchingWithOptions:)` registers the `BGAppRefreshTask` identifier, schedules `BGAppRefreshTaskRequest`, and invokes a Rust C FFI sync function with an expiration callback that cancels the Tokio task before iOS kills the process. |
| **`UNUserNotificationCenter`** (local notifications for new mail / Reminders) | **Yes.** `rune-notify` has a full iOS backend (`crates/rune-notify/src/ios.rs`, `ios/delegate.rs`, `ios/badge.rs`) using `UNUserNotificationCenter` directly, and `host.rs:412` explicitly leaves `UNUserNotificationCenter.delegate` untouched for it. | Works out of the box if `rune_notify::prepare()` / `on_click()` is called before `App::run()`. | Works out of the box: call `rune_notify::prepare()` (via a Rust init FFI call) inside `didFinishLaunchingWithOptions:` so cold-launch notification taps are captured and buffered. |
| **Keychain** (OAuth tokens & IMAP/SMTP passwords) | **Partially.** `rune::credentials::Credentials::system()` (`crates/rune/src/credentials/apple.rs`) compiles for `target_vendor = "apple"` (macOS + iOS) and already handles the iOS `SecItemDelete` / `kSecMatchLimit` quirk (`apple.rs:42–45`, `248–257`). | **Background-refresh caveat (applies to both hosts):** `apple.rs:159–167` does **not** set `kSecAttrAccessible` in `SecItemAdd`, so iOS defaults to `kSecAttrAccessibleWhenUnlocked`. During a `BGAppRefreshTask` while the phone is locked, Keychain reads fail with `errSecInteractionNotAllowed` (`-25308` -> `CredentialError::Denied`). | Same caveat — easy to fix with a small iOS `CredentialStore` impl (in Rust or Swift) that writes `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` (or by upstreaming an accessibility option to `rune::credentials::apple`). |

---

## 4. Archiving, Signing, and TestFlight Upload

### `scripts/ios-app` gaps for TestFlight

Inspecting `scripts/ios-app` lines 480–547:

- Produces a `.app` directory, runs `codesign --force --sign <identity> [--entitlements ...]`, and zips `Payload/<Name>.app` into a `.ipa`.
- **Missing for TestFlight / App Store Connect:**
  - No `.xcarchive` bundle and no `.dSYM` extraction/bundling for crash symbolication in App Store Connect / Xcode Organizer.
  - No `xcodebuild -exportArchive` validation against an App Store distribution provisioning profile and `ExportOptions.plist` (which also injects required `Info.plist` keys such as `DTPlatformVersion`, `DTSDKName`, `DTXcode`, `DTXcodeBuild` that App Store Connect validates on upload).
  - No asset-catalog / LaunchScreen storyboard / Xcode project build-setting integration (`BGTaskSchedulerPermittedIdentifiers`, `UIBackgroundModes`, `CFBundleURLTypes`, `keychain-access-groups` entitlement).

### `scripts/ios-lib` + Xcode shell TestFlight pipeline

Matches Rune's own CI (`.github/workflows/ios.yml`) and standard Apple CI signing:

1. **Build Rust XCFramework:** `scripts/ios-lib` (or a thin Normie wrapper script) compiles `normie-ios` (`crate-type = ["staticlib", "rlib"]`) for `aarch64-apple-ios` (`--release`) and packages `NormieCore.xcframework` via `xcodebuild -create-xcframework` (plus `aarch64-apple-ios-sim` for local Simulator runs).
2. **Archive in Xcode / CI:** Thin Xcode project (`ios/Normie.xcodeproj`, linking local `ios/RuneView` package + `NormieCore.xcframework`) runs:
   - `xcodebuild archive -scheme Normie -destination "generic/platform=iOS" -archivePath build/Normie.xcarchive`
   - Generates full `.xcarchive` with `dSYMs/` and Apple-required `DT*` `Info.plist` metadata.
3. **Export & Upload to TestFlight:**
   - `xcodebuild -exportArchive -archivePath build/Normie.xcarchive -exportOptionsPlist ios/ExportOptions.plist -exportPath build/export` (with stored Apple Distribution certificate + App Store provisioning profile in CI keychain, or `-allowProvisioningUpdates` with App Store Connect API key).
   - Upload via `xcrun altool --upload-app` (or `xcodebuild -exportArchive` with `destination=upload` and `-authenticationKeyPath`).

---

## Primary Sources Cited

- Rune checkout (`rev 5139366a59856140d5703463abc706679560d013`):
  - `IOS.md`
  - `scripts/ios-app`, `scripts/ios-lib`
  - `ios/RuneView/Package.swift`, `ios/RuneView/Sources/CRuneView/include/RuneView.h`, `ios/RuneView/Sources/RuneView/{RuneHostView.swift,RuneViewController.swift,RuneViewHandle.swift}`
  - `crates/rune/src/native_view/mod.rs`, `crates/rune/src/native_view/ios/{mod.rs,focus.rs}`, `crates/rune/src/native_view/macos/mod.rs`
  - `crates/rune/src/platform/ios/{host.rs,host/native/scene.rs,ffi.rs,view.rs,view/uiview.rs,view/step.rs,view/top.rs,view/bg_task.rs,view/trackpad.rs}`
  - `crates/rune/src/credentials.rs`, `crates/rune/src/credentials/apple.rs`
  - `crates/rune-notify/src/ios.rs`, `crates/rune-notify/src/ios/delegate.rs`
  - `.github/workflows/ios.yml`
- Normie workspace:
  - `Cargo.toml`, `Cargo.lock`, `crates/normie-app/Cargo.toml`
  - `crates/normie-app/src/reader/{mod.rs,webview_macos.rs}`
  - `crates/normie-app/src/ui/reader.rs`
  - `crates/normie-app/src/credentials.rs`
  - `crates/normie-sync/src/oauth.rs`
- Crates.io registry (`Cargo.lock` pin):
  - `objc2-web-kit 0.3.2` (`src/generated/WKWebView.rs`, `WKNavigationDelegate.rs`, `WKUIDelegate.rs`, `WKScriptMessage.rs`)