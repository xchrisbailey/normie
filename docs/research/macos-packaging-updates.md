# Research: macOS Rust `.app` Bundling, Signing, Notarization, and Self-Updates

Research ticket: [#142](https://github.com/xchrisbailey/normie/issues/142) (Parent: [#139](https://github.com/xchrisbailey/normie/issues/139); feeds decisions [#147](https://github.com/xchrisbailey/normie/issues/147) and [#148](https://github.com/xchrisbailey/normie/issues/148)).

## 1. Executive Summary

- **Replacing `electron-builder`:** A dedicated build/package script (mirroring `scripts/package.mjs` and modeled on `anomalyco/rune`'s `scripts/mac_app_bundle.py` / Tauri's `app.rs` inside-out signing) is preferable to `cargo-bundle`, because `cargo-bundle` explicitly does not support arbitrary `Contents/` subdirectories or full nested-framework/XPC signing workflows (`burtonageo/cargo-bundle` `src/bundle/osx_bundle.rs`).
- **Hardened Runtime & Entitlements:** Dropping Electron/V8 lets Normie drop `com.apple.security.cs.allow-jit` from `build/entitlements.mac.plist`. Apple's `WKWebView` executes JavaScriptCore JIT inside system-shipped XPC services (`/System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc`), which carry their own Apple entitlements. For a non-sandboxed Developer ID build, the Rust host app needs **no special entitlements** (`<dict/>`) under Hardened Runtime.
- **Notarization & Distribution:** Notarize and staple `Normie.app` **before** archiving `Normie-<version>-arm64-mac.zip` (with `ditto -ck --keepParent`) and creating `Normie-<version>-arm64.dmg` (via `hdiutil`), then sign, notarize, and staple the `.dmg` as well.
- **Self-Updater Choice (`src/main/updates.ts` vs Sparkle 2):**
  - **Custom Rust updater** keeps Normie's existing `UpdateState` UI (`src/renderer/UpdateBadge.tsx`, tray, command palette), GitHub Releases JSON/feed model, and `stubUpdateFeed()` smoke-test pattern, and can reuse `renamex_np(RENAME_SWAP)` + `flock` from `anomalyco/rune`. However, it must implement download verification (Ed25519 or `SecStaticCodeCheckValidityWithErrors`), quarantine removal, and privilege handling if `/Applications/Normie.app` is not user-writable.
  - **Sparkle 2** (`Sparkle.framework` + `appcast.xml` + EdDSA) solves privilege escalation (`launchd` installer), quarantine/Gatekeeper pre-scans, and delta updates out of the box, and supports custom UI via `SPUUserDriver`, at the cost of bundling/signing `Sparkle.framework` (and its nested `Autoupdate` / `Updater.app` / XPC services), bridging Obj-C from Rust, and generating/signing `appcast.xml` in CI.
- **Critical `v0.1.x` -> `v0.2.0` Upgrade-Path Finding:** Existing signed Electron `v0.1.x` installs (`src/main/updates.ts` -> `update.electronjs.org` -> `Squirrel.Mac`) **can** download, verify, quit, and replace `/Applications/Normie.app` with a signed/notarized Rust `v0.2.0` `.zip`, **provided** the `.zip` name contains `-arm64` + `-(mac|darwin|osx)`, `Info.plist` keeps `CFBundleIdentifier = dev.normie.app` and `CFBundleExecutable = Normie`, and the bundle is signed by the same Team ID (`5U2B7W5F39`). **However, automatic relaunch will fail with `ENOENT`** on macOS 11+ because `ShipIt` hardcodes `posix_spawn` against `Contents/Frameworks/Squirrel.framework/Resources/ShipIt` inside the newly swapped app bundle (`Squirrel/Squirrel.Mac` `ShipIt-main.m`) — unless `v0.2.0` includes a tiny signed transition trampoline binary at that exact path.
- **Keychain Continuity:** Electron's `safeStorage` stores a 128-bit random password in the **file-based `login.keychain-db`** under `service = "normie Safe Storage"`, `account = "normie"`, and encrypts `SafeStorageSecrets` `.bin` files using `v10` + `PBKDF2-HMAC-SHA1("saltysalt", 1003)` + `AES-128-CBC`. Because `/Applications/Normie.app`'s designated requirement checks only `identifier "dev.normie.app"` and `subject.OU = "5U2B7W5F39"` (not a code hash), a Rust `v0.2.0` binary with `dev.normie.app` signed by Team `5U2B7W5F39` retains silent access to `"normie Safe Storage"` and can decrypt existing credentials without forcing users to re-authenticate.

---

## 2. Native Rust macOS `.app` Bundle Layout, `Info.plist`, and Icons

### 2.1 Current Normie Setup

- `package.json` (`"build"`, lines 75-109) uses `electron-builder` (`26.18.0`) with `appId: "dev.normie.app"`, `productName: "Normie"`, `mac.category: "public.app-category.productivity"`, `mac.icon: "build/icon.png"`, `mac.entitlements: "build/entitlements.mac.plist"`, and `arm64` targets `dmg` and `zip`.
- `scripts/package.mjs` selects local signing identity via `scripts/signing-identity.mjs` (Developer ID Application -> self-signed `"Normie Local Signing"` -> ad-hoc `-`) or relies on `CSC_LINK` / `CSC_KEY_PASSWORD` / `APPLE_API_*` in CI (`.github/workflows/release.yml`, lines 61-72).
- `scripts/render-icon.mjs` renders `build/icon.svg` to `build/icon.png` (1024x1024) by launching a hidden Electron `BrowserWindow`, which `electron-builder` converts to `.icns`.

### 2.2 `cargo-bundle` vs. Manual Bundle Assembly

- `burtonageo/cargo-bundle` (`src/bundle/osx_bundle.rs`, lines 15-17) explicitly documents: _"Currently, cargo-bundle does not support Frameworks, nor does it support placing arbitrary files into the `Contents` directory of the bundle."_
- For a Rust + Rune macOS app (and especially if bundling `Sparkle.framework` or a `ShipIt` transition trampoline, custom `Info.plist` keys, or CI keychain/notary flows), a small packaging script (analogous to `scripts/package.mjs` or `anomalyco/rune`'s `scripts/mac_app_bundle.py` + `scripts/mac_app_install.py`, and Tauri's `crates/tauri-bundler/src/bundle/macos/app.rs`) gives full control over bundle layout, inside-out `codesign`, `ditto`, `hdiutil`, `notarytool`, and `stapler`.
- Note on `anomalyco/rune`'s `scripts/mac-app` (`scripts/mac-app.md`): Rune's existing `scripts/mac-app` explicitly documents itself as a **development installer** (`CFBundleShortVersionString = 0.0.1`, no `CFBundleVersion`, no `--options runtime`, no `--timestamp`, falls back to ad-hoc `-`). For release distribution, the packaging script must enforce full release metadata, Hardened Runtime, strict Developer ID signing (no ad-hoc fallback in CI), notarization, and stapling.

### 2.3 Target `.app` Bundle Layout

Standard Apple bundle layout (matching `/Applications/Normie.app/Contents` and `tauri-bundler` `app.rs` / `cargo-bundle` `osx_bundle.rs`):

```text
Normie.app/
  Contents/
    Info.plist
    PkgInfo                 # 8 bytes: "APPL????"
    MacOS/
      Normie                # Main arm64 Mach-O executable (matches CFBundleExecutable)
    Resources/
      icon.icns             # Generated from build/icon.svg -> .iconset -> iconutil
    Frameworks/             # Only if bundling Sparkle.framework or v0.2.0 ShipIt trampoline
    _CodeSignature/
      CodeResources         # Created by codesign
```

### 2.4 `Info.plist` Keys

Inspected from the live signed Electron release `/Applications/Normie.app/Contents/Info.plist` (`v0.1.1`) via `plutil -p`:

| Key                                                                                                          | Electron `v0.1.1` value                                              | Rust `v0.2.0` recommendation                                        | Notes                                                                                                                           |
| ------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------- | ------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `CFBundleIdentifier`                                                                                         | `dev.normie.app`                                                     | **`dev.normie.app`** (must keep)                                    | Required for Squirrel `v0.1.x` -> `v0.2.0` matching, LaunchServices, and Keychain continuity.                                   |
| `CFBundleExecutable`                                                                                         | `Normie`                                                             | **`Normie`** (must keep)                                            | Required so `SQRLInstaller` `renamedTargetIfNeededWithTargetURL` does not rename `Normie.app` during upgrade (see Section 5.4). |
| `CFBundleName` / `CFBundleDisplayName`                                                                       | `Normie`                                                             | `Normie`                                                            | User-visible app name.                                                                                                          |
| `CFBundlePackageType`                                                                                        | `APPL`                                                               | `APPL`                                                              | Standard macOS application package type.                                                                                        |
| `CFBundleShortVersionString`                                                                                 | `0.1.1`                                                              | `0.2.0` (SemVer from tag/manifest)                                  | Checked by Squirrel if `ElectronSquirrelPreventDowngrades` were set, and displayed in Finder / About panel.                     |
| `CFBundleVersion`                                                                                            | `0.1.1`                                                              | `0.2.0` (or monotonic build number)                                 | Read by `NSBundle+SQRLVersionExtensions` (`kCFBundleVersionKey`) and Sparkle (`CFBundleVersion`).                               |
| `CFBundleIconFile`                                                                                           | `icon.icns`                                                          | `icon.icns` (or `icon`)                                             | Points to `Contents/Resources/icon.icns`.                                                                                       |
| `LSApplicationCategoryType`                                                                                  | `public.app-category.productivity`                                   | `public.app-category.productivity`                                  | Matches `package.json` `build.mac.category`.                                                                                    |
| `LSMinimumSystemVersion`                                                                                     | `13.0`                                                               | `13.0` (or Rune's minimum macOS target)                             | macOS deployment target.                                                                                                        |
| `NSHighResolutionCapable`                                                                                    | `true`                                                               | `true`                                                              | Retina rendering.                                                                                                               |
| `NSHumanReadableCopyright`                                                                                   | `Copyright © 2026 Chris Bailey`                                      | `Copyright © 2026 Chris Bailey`                                     | Shown in Finder Get Info / About box.                                                                                           |
| `NSPrincipalClass` / `NSMainNibFile`                                                                         | `AtomApplication` / `MainMenu`                                       | `NSApplication` (if Cocoa) or omit `NSMainNibFile`                  | Electron-specific `AtomApplication` must be dropped.                                                                            |
| `ElectronAsarIntegrity`, `LSEnvironment.MallocNanoZone`                                                      | Electron-only                                                        | **Drop**                                                            | Electron/Chromium artifacts.                                                                                                    |
| `NSCameraUsageDescription`, `NSMicrophoneUsageDescription`, `NSAudioCaptureUsageDescription`, `NSBluetooth*` | Present via Electron defaults                                        | **Drop** (unless a feature uses them)                               | Mail client does not need camera/mic/Bluetooth usage strings.                                                                   |
| `NSAppTransportSecurity`                                                                                     | `NSAllowsArbitraryLoads = true` + `localhost`/`127.0.0.1` exceptions | Omit unless embedded `WKWebView` / local dev needs `localhost` HTTP | Rust IMAP/SMTP/HTTPS clients (`rustls`/URLSession) do not need `NSAllowsArbitraryLoads`.                                        |

### 2.5 Icon Pipeline Without Electron

`scripts/render-icon.mjs` currently uses Electron `BrowserWindow.capturePage()` to rasterize `build/icon.svg` to `build/icon.png`. Without Electron in the build:

1. Rasterize `build/icon.svg` at 1024x1024 (e.g., via `resvg`, `rsvg-convert`, or checked-in `build/icon.png`).
2. Generate standard `.iconset` sizes (`16, 32, 64, 128, 256, 512, 1024`, including `@2x` variants) with `sips -z` into `Normie.iconset/`.
3. Convert with macOS built-in `iconutil --convert icns --output Contents/Resources/icon.icns Normie.iconset` (verified available on macOS: `Usage: iconutil --convert ( icns | iconset) [--output file] file [icon-name]`).

---

## 3. Code Signing, Hardened Runtime Entitlements, `.dmg`/`.zip`, Notarization, and Stapling

### 3.1 Hardened Runtime & Entitlements (`build/entitlements.mac.plist`)

Currently `build/entitlements.mac.plist` contains only:

```xml
<key>com.apple.security.cs.allow-jit</key>
<true/>
```

With a comment explaining it exists for V8 (`electron-builder`). For a native Rust + Rune macOS app (even if it embeds `WKWebView` for rendering HTML email bodies):

- **Drop `com.apple.security.cs.allow-jit`:** Inspecting `/System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc` directly on macOS via `codesign -d --entitlements -` confirms that Apple's system `WebContent` XPC service runs out-of-process with its own Apple entitlements (`com.apple.security.cs.allow-jit`, `com.apple.private.verified-jit`, `com.apple.security.cs.single-jit`). The host application linking `WebKit.framework` / `WKWebView` does not map `MAP_JIT` memory in its own process and does not need `allow-jit` or `allow-unsigned-executable-memory`.
- **Network & Keychain under Hardened Runtime (Non-Sandboxed):** Apple's Hardened Runtime documentation and Tauri's `tauri-bundler` distinguish between **Hardened Runtime** (mandatory for notarization) and **App Sandbox** (`com.apple.security.app-sandbox`):
  - Without App Sandbox, outbound network sockets (IMAP, SMTP, OAuth HTTPS, `WKWebView` remote image loading if enabled), local loopback OAuth callback servers (`src/main/auth/google-oauth.ts`), and `login.keychain-db` access via `SecItemCopyMatching` are **all permitted without entitlements**.
  - **Only if** App Sandbox (`com.apple.security.app-sandbox = true`) were enabled would `com.apple.security.network.client` (outbound IMAP/SMTP/HTTPS), `com.apple.security.network.server` (loopback OAuth redirect listener), `keychain-access-groups` (Data Protection Keychain), and Sparkle XPC entitlements (`com.apple.security.temporary-exception.mach-lookup.global-name` for `dev.normie.app-spks` / `dev.normie.app-spki`, per Sparkle `Documentation/Sandboxing.md`) be required. Note that App Sandbox also blocks direct access to `~/Library/Application Support/normie/` outside the app's sandbox container (`~/Library/Containers/dev.normie.app/...`) unless migration/entitlements are explicitly handled.
- **Recommendation:** Keep Normie **non-sandboxed with Hardened Runtime enabled** (matching Electron `v0.1.x`) and use an empty entitlements dict (`<dict/>`) in `build/entitlements.mac.plist` (or omit `--entitlements` unless needed later).

### 3.2 Code Signing in CI and Locally

Inspected from `.github/workflows/release.yml`, `scripts/package.mjs`, `scripts/signing-identity.mjs`, and `tauri-bundler/src/bundle/macos/sign.rs`:

1. **CI Keychain Setup (`.github/workflows/release.yml`):**
   - `electron-builder` previously decoded `CSC_LINK` (base64 `.p12`) and `CSC_KEY_PASSWORD` into a temporary keychain internally. Replacing `electron-builder` means `.github/workflows/release.yml` must explicitly:
     - Create an ephemeral keychain (`security create-keychain -p "$KEYCHAIN_PASS" build.keychain`), unlock it (`security unlock-keychain`), set timeout, and prepend it to the search list (`security list-keychains -d user -s build.keychain login.keychain-db`).
     - Decode `CSC_LINK` to a temp `.p12` and run `security import ... -k build.keychain -P "$CSC_KEY_PASSWORD" -T /usr/bin/codesign`.
     - Run `security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$KEYCHAIN_PASS" build.keychain` so `codesign` can use the private key non-interactively without a GUI prompt.
     - Delete the ephemeral keychain in an `if: always()` cleanup step.
2. **Inside-Out Signing Order:**
   - Apple notarization and Gatekeeper require signing nested code inside-out before signing the outer `.app` bundle (explicitly noted in Sparkle's `sandboxing/index.md` and `tauri-bundler/src/bundle/macos/app.rs`):
     1. Any `.dylib`, nested helper executables, or `.framework` components (e.g., `Sparkle.framework/Versions/B/{XPCServices/Installer.xpc,XPCServices/Downloader.xpc,Autoupdate,Updater.app}`, then `Sparkle.framework`).
     2. `Normie.app/Contents/MacOS/Normie` (or signing `Normie.app` last).
   - Sign command for release builds:
     ```sh
     codesign --force --options runtime --timestamp --entitlements build/entitlements.mac.plist --sign "$SIGN_IDENTITY" Normie.app
     ```
     (Do **not** pass `--deep` if nested helpers/XPC services carry distinct entitlements; sign nested items individually first.)
   - Local developer builds (`scripts/signing-identity.mjs`) can keep the same fallback chain (`Developer ID Application: ...` -> `Normie Local Signing` -> `-`), omitting `--options runtime` and `--timestamp` when `teamId` is absent, just as `scripts/package.mjs` lines 26-31 do today.

### 3.3 Creating, Notarizing, and Stapling `.zip` and `.dmg`

In `.github/workflows/release.yml` (lines 75-105), `electron-builder` previously notarized `Normie.app` before zipping/DMG creation, and CI notarized and stapled the `.dmg` separately. Without `electron-builder`:

1. **Sign `Normie.app`** with Hardened Runtime + timestamp.
2. **Notarize `Normie.app` via a staging `.zip` and staple `Normie.app` first** (Apple `notarytool` accepts `.zip`, `.dmg`, or `.pkg`, and `stapler` staples bundles/DMGs — **not** `.zip` archives directly):
   ```sh
   ditto -ck --keepParent Normie.app dist/Normie-${VERSION}-arm64-mac.zip
   xcrun notarytool submit dist/Normie-${VERSION}-arm64-mac.zip --key "$APPLE_API_KEY" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_KEY_ISSUER" --wait
   xcrun stapler staple Normie.app
   ```
   **Re-create `dist/Normie-${VERSION}-arm64-mac.zip` from the stapled `Normie.app`** via `ditto -ck --keepParent Normie.app dist/Normie-${VERSION}-arm64-mac.zip`! That ensures the `.app` extracted by the self-updater has a stapled `Contents/CodeResources` notarization ticket for offline first launch, and preserves symlinks/permissions/xattrs (`ditto` is the exact tool `Squirrel.Mac`'s `SQRLZipArchiver.m` uses via `/usr/bin/ditto -xk`).
3. **Create, sign, notarize, and staple the `.dmg`:**
   - Stage `Normie.app` and a `/Applications` symlink in a temp directory, then build a compressed UDIF image:
     ```sh
     hdiutil create -volname "Normie" -srcfolder "$DMG_STAGE" -ov -format UDZO "dist/Normie-${VERSION}-arm64.dmg"
     ```
     _(Note: running `hdiutil create -help` on macOS prints `WARNING: 'hdiutil create ...' is deprecated. Please use 'diskutil image create ...' instead.` — `hdiutil create` still works today, and `diskutil image create` is its modern macOS replacement to watch.)_
   - Sign the `.dmg` (`codesign --force --sign "$SIGN_IDENTITY" --timestamp "dist/Normie-${VERSION}-arm64.dmg"`), submit to `xcrun notarytool submit ... --wait`, and run `xcrun stapler staple "dist/Normie-${VERSION}-arm64.dmg"`.
4. **Verify Gatekeeper acceptance** (keeping the exact checks from `.github/workflows/release.yml` lines 98-105):
   - `codesign --verify --deep --strict --verbose=2 Normie.app`
   - `spctl --assess --type execute --verbose=2 Normie.app`
   - `xcrun stapler validate Normie.app`
   - `spctl --assess --type open --context context:primary-signature --verbose=2 dist/Normie-${VERSION}-arm64.dmg`
   - `xcrun stapler validate dist/Normie-${VERSION}-arm64.dmg`

---

## 4. Self-Updating Architecture: Custom Rust Updater vs. Sparkle 2

### 4.1 How Normie Updates Today

- `src/main/updates.ts` (`startUpdates`), `src/main/index.ts` (lines 648-697, 815-821), and `src/renderer/UpdateBadge.tsx`:
  - Only active when packaged (`app.isPackaged`), built as a release (`NORMIE_RELEASE=1`), and running from an Applications folder (`app.isInApplicationsFolder()`). Otherwise reports `{ type: 'off', reason: 'source' | 'location' }` and offers a "Move to Applications" dialog (`app.moveToApplicationsFolder()`).
  - Polls `https://update.electronjs.org/xchrisbailey/normie/darwin-arm64/<version>` 30s after launch and every 4 hours, plus manual `Check for Updates` / `Restart to Update` via App menu, tray menu, and command palette (`update.check`, `update.install`).
  - Surface states: `idle | off | checking | current | downloading | ready | error` (`src/core/types.ts`).
  - Smoke-tested (`src/main/smoke.ts`, `src/main/update-feed.ts`) via `NORMIE_UPDATE_FEED` pointing at a local HTTP server (`stubUpdateFeed()`).

### 4.2 Option A: Custom Rust Updater

A Rust updater in Normie mirrors `src/main/updates.ts` without Electron or Objective-C frameworks:

- **Feed:** Either continue querying `https://update.electronjs.org/xchrisbailey/normie/darwin-arm64/<version>` (or GitHub Releases API `/repos/xchrisbailey/normie/releases/latest`, or a static signed JSON manifest attached to each GitHub Release).
  - **Caveat with `update.electronjs.org` alone:** `update.electronjs.org` returns only `{ name, notes, url }` with **no cryptographic hash or Ed25519 signature** (`electron/update.electronjs.org/src/updates.ts` lines 253-257), so `SQRLUpdater.m`'s `verifyFileAtURL` size/SHA-256 check is skipped; security relies on HTTPS + Apple `SecStaticCodeCheckValidityWithErrors` against the running app's designated requirement (`identifier "dev.normie.app"` + Team ID `5U2B7W5F39`). A custom release manifest (or Sparkle `appcast.xml`) can add explicit SHA-256 + length checks or Ed25519 signatures.
- **Download & Extract:** Download `.zip` to a temp directory, unarchive with `/usr/bin/ditto -xk` (preserving symlinks, resource forks, and code signatures).
- **Verification before swap:**
  1. Locate `.app` bundle with `CFBundleIdentifier == "dev.normie.app"` and `CFBundleShortVersionString` > running version (SemVer compare, preventing accidental downgrades).
  2. Verify code signature with `SecStaticCodeCreateWithPath` + `SecStaticCodeCheckValidityWithErrors(..., kSecCSCheckNestedCode | kSecCSStrictValidate | kSecCSCheckAllArchitectures, running_designated_requirement, ...)` (identical check to `SQRLCodeSignature.m` line 121).
  3. Clear `com.apple.quarantine` xattrs (`removexattr(..., "com.apple.quarantine", XATTR_NOFOLLOW)`, as in `SQRLInstaller.m` lines 488-525) so first launch after swap does not show an unexpected quarantine dialog.
- **Atomic Swap & Relaunch:**
  - Use `anomalyco/rune`'s shared install protocol (`scripts/mac_app_bundle.py`, `scripts/mac-app.md`): take an exclusive POSIX `flock` on sibling `.Normie.app.install.lock`, stage the verified bundle in a sibling temp directory `.Normie.app.install-*` (same filesystem volume, guaranteeing `renamex_np` works), and swap with `renamex_np(stage, live, RENAME_SWAP)` — retaining rollback capability if launch fails.
  - Note on **permissions**: `renamex_np` in `/Applications` works without elevation if the user owns `/Applications/Normie.app` or is an admin with `/Applications` write access (standard for drag-and-drop DMG installs by admin users). If `/Applications/Normie.app` is owned by `root` or another user and the current user is non-admin, unprivileged `renamex_np` will fail with `EACCES`/`EPERM`; handling that case requires either instructing the user / installing to `~/Applications` or adding a privileged helper (`launchd` / `SMAppService`), whereas Squirrel/Sparkle already implement privileged escalation via `launchd`.
  - **Relaunch:** On macOS, a running app cannot safely `NSWorkspace` relaunch after its own on-disk binary was swapped (`ShipIt-main.m` documents that macOS 11+ requires the calling executable or helper to exist on disk, or use a detached post-exit helper like `/usr/bin/open -n /Applications/Normie.app` spawned from a brief child process / `launchd` transient job after parent PID exits).

### 4.3 Option B: Sparkle 2 (`Sparkle.framework` + `appcast.xml`)

Verified from `sparkle-project/Sparkle` (`README.markdown`, `Documentation/Security.md`, `Package.swift`) and `sparkle-project/sparkle-project.github.io` (`documentation/index.md`, `publishing/index.md`, `programmatic-setup/index.md`, `sandboxing/index.md`):

- **How it works:**
  - Embed `Sparkle.framework` in `Normie.app/Contents/Frameworks/` (requires `@rpath` `@loader_path/../Frameworks` or `@executable_path/../Frameworks` on `Normie`).
  - Configure `Info.plist`: `SUFeedURL` (HTTPS URL to `appcast.xml`) and `SUPublicEDKey` (base64 Ed25519 public key).
  - Drive via `SPUStandardUpdaterController` or `SPUUpdater` + custom `SPUUserDriver` (preserving Normie's `UpdateBadge`, command palette, and tray UI instead of Sparkle's stock Cocoa dialogs).
  - In CI (`.github/workflows/release.yml`), run Sparkle's `generate_appcast` or `sign_update --ed-key-file -` (piped from a GitHub secret, per Sparkle 2.2.2+ security guidance) to produce/sign `appcast.xml` with `sparkle:edSignature` and `length`, and publish `appcast.xml` (e.g., on GitHub Releases or GitHub Pages).
- **Trade-offs vs. Custom Rust Updater:**
  - **Pros:** Handles EdDSA + Apple code-signature verification, `appcast.xml` parsing, delta updates, macOS 14.4+ Gatekeeper pre-scanning (`#2505`), `com.apple.quarantine` handling, and `launchd`-based privileged install into `/Applications` out of the box.
  - **Cons:** Adds an Objective-C/Swift framework dependency (`Sparkle.framework`) to a Rust/Rune build; requires Rust FFI (`objc2` or a tiny Objective-C/Swift static shim); requires inside-out signing of `Sparkle.framework/Versions/B/Autoupdate` and `Updater.app` (and stripping `XPCServices` if non-sandboxed, per Sparkle `sandboxing/index.md`); and adds `generate_appcast` + EdDSA key management to `.github/workflows/release.yml`.

---

## 5. Critical Upgrade-Path Audit: Signed Electron `v0.1.x` -> Signed Rust `v0.2.0`

Tracing every single step executed by an installed Electron `v0.1.x` app (`src/main/updates.ts`) when updating to a Rust `v0.2.0` GitHub Release:

### 5.1 Step 1 — `src/main/updates.ts` Gate & Request URL

- `src/main/updates.ts` lines 49-59 & 67:
  - Only runs when `app.isPackaged && opts.release && app.isInApplicationsFolder()` (`NORMIE_RELEASE=1` at build time, app inside `/Applications` or `~/Applications`).
  - Calls `autoUpdater.setFeedURL({ url: "https://update.electronjs.org/xchrisbailey/normie/darwin-arm64/" + app.getVersion() })`.

### 5.2 Step 2 — `update.electronjs.org` Asset Matching

Inspected from `electron/update.electronjs.org` (`src/updates.ts` lines 204-260 and `src/asset-platform.ts` lines 1-10):

- Requires a GitHub Release on `xchrisbailey/normie` where:
  1. `semver.valid(release.tag_name)` is true (e.g. `v0.2.0`), `!release.draft`, `!release.prerelease`, and `semver.gt("0.2.0", "0.1.x")`.
  2. An attached asset matches `/.*-(mac|darwin|osx).*\.zip$/i` **and** contains `-arm64` (or `-universal`).
  - **Trap to avoid:** If the `.zip` asset were named `Normie-0.2.0.zip` or `Normie-0.2.0-mac.zip` (omitting `-arm64`), `assetPlatform()` classifies it as `DARWIN_X64`, and `darwin-arm64` clients receive `204 No Content` / miss the update! Keeping `Normie-0.2.0-arm64-mac.zip` (matching `v0.1.3`'s `Normie-0.1.3-arm64-mac.zip`) passes cleanly.

### 5.3 Step 3 — `Squirrel.Mac` Download, Unarchive, and Bundle Discovery

Inspected from `Squirrel/Squirrel.Mac` (`SQRLUpdater.m` lines 675-755, 860-898; `SQRLZipArchiver.m` lines 102-112):

- Downloads the `.zip` URL returned by `update.electronjs.org` to `update.zip` and unarchives via `/usr/bin/ditto -xk update.zip <downloadDirectory>`.
  - **Requirement:** The `.zip` MUST be created with `ditto -ck --keepParent Normie.app ...` (or an equivalent symlink/xattr-preserving zip tool) with `Normie.app` inside (not a `.dmg`, not bare files).
- `updateBundleMatchingCurrentApplicationInDirectory:` enumerates `<downloadDirectory>` (skipping package descendants and hidden files) for an `.app` (`kUTTypeApplicationBundle`) where `bundle.bundleIdentifier` equals `NSRunningApplication.currentApplication.bundleIdentifier` (`dev.normie.app`).
  - **Requirement:** Rust `Normie.app/Contents/Info.plist` MUST have `CFBundleIdentifier = dev.normie.app`.

### 5.4 Step 4 — `Squirrel.Mac` Code Signature, Version, and Rename Checks

Inspected from `SQRLUpdater.m` (lines 964-1045), `SQRLCodeSignature.m` (lines 48-135), `SQRLInstaller.m` (lines 160-200, 560-585), and the live `/Applications/Normie.app` (`v0.1.1`) signature:

- **Code signature (`SQRLCodeSignature.m:121`):** Squirrel captures `SecCodeCopyDesignatedRequirement` from the running `v0.1.x` binary and validates the extracted `v0.2.0` `.app` with:
  ```objc
  SecStaticCodeCheckValidityWithErrors(
      staticCode,
      kSecCSCheckNestedCode | kSecCSStrictValidate | kSecCSCheckAllArchitectures,
      self.requirement,
      &validityError
  );
  ```
  On the live signed `/Applications/Normie.app`, `codesign -d -r-` reports the exact designated requirement:
  ```text
  designated => identifier "dev.normie.app" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] /* exists */ and certificate leaf[field.1.2.840.113635.100.6.1.13] /* exists */ and certificate leaf[subject.OU] = "5U2B7W5F39"
  ```
  - **Requirement:** Rust `v0.2.0` `Normie.app` MUST be signed with the **same Apple Developer ID Application certificate / Team ID (`5U2B7W5F39`)**, have `identifier "dev.normie.app"`, and pass `codesign --verify --deep --strict` cleanly (all nested binaries/frameworks signed, no broken symlinks).
- **Version downgrade check (`SQRLUpdater.m:973-1015`):** Only runs if `ElectronSquirrelPreventDowngrades` is `YES` in the running `Info.plist` (absent in `/Applications/Normie.app/Contents/Info.plist`), and `0.2.0` > `0.1.x` passes regardless.
- **Executable / bundle rename check (`SQRLUpdater.m:1037` & `SQRLInstaller.m:560-585`):**
  - If `CFBundleExecutable` in `v0.1.x` matches the `.app` stem (`Normie` == `Normie`), `useUpdateBundleName` is `YES`, and `SQRLInstaller` calls `renamedTargetIfNeededWithTargetURL:sourceURL:`, which renames the target `.app` to `<sourceBundle.CFBundleExecutable>.app`.
  - **Requirement:** Keep `CFBundleExecutable = Normie` (`Contents/MacOS/Normie`) in `v0.2.0` so `/Applications/Normie.app` stays `/Applications/Normie.app` (not renamed to e.g. `/Applications/normie.app`).

### 5.5 Step 5 — **CRITICAL CATCH:** Automatic Relaunch in `ShipIt-main.m`

Inspected from `Squirrel/Squirrel.Mac` (`Squirrel/ShipIt-main.m` lines 210-285):

- After `SQRLInstaller` moves the old Electron `Normie.app` aside, moves the new Rust `Normie.app` into `/Applications/Normie.app`, and deletes the old backup, `ShipIt` must relaunch `/Applications/Normie.app`.
- Because `NSWorkspace` on macOS 11+ fails if the calling binary (`ShipIt`) was unlinked when the old bundle was deleted, `ShipIt-main.m` (lines 212-238) runs `posix_spawn` on **`NSProcessInfo.processInfo.arguments[0]`** — which is:
  ```text
  /Applications/Normie.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt
  ```
  with arguments: `[".../ShipIt", "___launch___", "/Applications/Normie.app"]` (which then calls `[NSWorkspace.sharedWorkspace launchApplicationAtURL:bundleURL ...]`).
- **Impact for `v0.1.x` -> `v0.2.0`:**
  - If Rust `v0.2.0` `Normie.app` does **not** contain `Contents/Frameworks/Squirrel.framework/Resources/ShipIt`:
    1. Download, signature verification, quit, and **atomic replacement of `/Applications/Normie.app` with Rust `v0.2.0` WILL ALL SUCCEED.**
    2. `posix_spawn` at `.../Squirrel.framework/Resources/ShipIt` will fail with `ENOENT` (`No such file or directory`). The user's `v0.1.x` app closes, `/Applications/Normie.app` is now Rust `v0.2.0`, **but Normie does not reopen automatically** until the user launches it manually.
  - **Mitigation (optional for transition release `v0.2.0` only):** Ship a tiny signed Mach-O executable (e.g. a 20-line Rust or C binary, signed with Team ID `5U2B7W5F39` during inside-out signing) at `Normie.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt` (inside a minimal valid `Squirrel.framework` structure or executable path so `codesign --verify --deep --strict` succeeds) that handles `argv[1] == "___launch___"` by running `/usr/bin/open <argv[2]>` (or `NSWorkspace`), then remove it in `v0.2.1+`.
  - _(Note: validate `codesign --verify --deep --strict` and `xcrun notarytool` on any stub placed under `Contents/Frameworks/` before shipping.)_

---

## 6. Keychain Continuity (`dev.normie.app`, Team ID `5U2B7W5F39`, and `safeStorage`)

Inspected from `src/main/auth/electron-stores.ts`, `scripts/signing-identity.mjs`, `electron/electron` (`shell/browser/electron_browser_main_parts.cc`), and `chromium/chromium` (`components/os_crypt/` & `crypto/apple/keychain_v2.mm`):

### 6.1 How Electron `v0.1.x` Stores Secrets on macOS

1. `SafeStorageSecrets` (`src/main/auth/electron-stores.ts`, lines 32, 47) encrypts OAuth `TokenSet` JSON and IMAP passwords via Electron's `safeStorage.encryptStringAsync()` and writes the resulting ciphertext bytes to `<userData>/<base64url(id)>.bin` (under `~/Library/Application Support/normie/`).
2. In Electron (`electron/electron` `shell/browser/electron_browser_main_parts.cc`, lines 686-688):
   ```cpp
   std::string app_name = electron::Browser::Get()->GetName();
   KeychainPassword::GetServiceName() = app_name + " Safe Storage";
   KeychainPassword::GetAccountName() = app_name;
   ```
   Because `package.json` has `"name": "normie"`, `service_name` is `"normie Safe Storage"` and `account_name` is `"normie"` (matching `scripts/signing-identity.mjs` line 1).
3. Chromium's `KeychainPassword::GetPassword()` (`components/os_crypt/common/keychain_password_mac.mm`, lines 50-97) calls `crypto::apple::KeychainV2::FindGenericPassword` / `AddGenericPassword` (`crypto/apple/keychain_v2.mm`, lines 105-203), storing a random 128-bit base64 password in the **legacy file-based `login.keychain-db`** (`SecItemCopyMatching` / `SecItemAdd` **without** `kSecUseDataProtectionKeychain`).
4. Chromium's `KeychainKeyProvider` (`components/os_crypt/async/browser/keychain_key_provider.mm`, lines 28-64) and `Encryptor::Key::Encrypt` (`components/os_crypt/async/common/encryptor.cc`, lines 135-235) encrypt each secret as:
   - Prefix: `"v10"` (3 ASCII bytes)
   - Cipher: `AES-128-CBC` (PKCS#7 padding) with fixed 16-byte IV `' '` × 16 (`0x20` × 16)
   - Key: `PBKDF2-HMAC-SHA1(password_from_keychain, salt = b"saltysalt", iterations = 1003, dkLen = 16)`

### 6.2 Continuity When Switching from Electron to Rust

- **Access Control & Prompts:** Per Apple Keychain Services docs (TN3137: _On Mac keychain APIs and implementations_) and `scripts/signing-identity.mjs` (lines 1-6), items in the file-based `login.keychain-db` authorize callers via the item's partition list (`teamid:5U2B7W5F39`) and trusted-application ACL (`SecTrustedApplication` designated requirement).
  - As verified on `/Applications/Normie.app` (`codesign -d -r-`), Normie's designated requirement pins **only** `identifier "dev.normie.app"` and `certificate leaf[subject.OU] = "5U2B7W5F39"` — **not** the executable's Mach-O hash.
  - Therefore, a rewritten Rust binary with `CFBundleIdentifier = dev.normie.app` signed with the same Developer ID (`5U2B7W5F39`) satisfies the existing ACL and partition list. Users who clicked "Always Allow" (or whose Developer ID team partition matches) will **not** get a Keychain prompt, or at most a single standard OS prompt if ACL migration is strict, and local ad-hoc / self-signed builds without a Team ID will prompt once per build (just as they do today).
- **Decrypting / Migrating Existing `v0.1.x` Secrets in Rust:**
  - Rust `v0.2.0` can read `"normie Safe Storage"` / `"normie"` directly via `SecItemCopyMatching` (`security-framework` crate), derive the 16-byte key with `PBKDF2-HMAC-SHA1` (`"saltysalt"`, 1003 rounds), strip `"v10"`, and decrypt the existing `.bin` files with `AES-128-CBC` (IV = `b"                "`).
  - Note that `safeStorage` does **not** store secrets directly as individual Keychain items (`accounts.ts` / `electron-stores.ts` store only the master key in Keychain and the encrypted `.bin` blobs in `userData`). Thus, Ticket #147 can either continue reading those `.bin` files via `"normie Safe Storage"` or perform a one-time migration into native per-account Keychain items under `dev.normie.app` (e.g., Data Protection Keychain with `kSecUseDataProtectionKeychain` or `login.keychain-db`).

---

## 7. Concrete Implications for Downstream Decisions

- **For [#148](https://github.com/xchrisbailey/normie/issues/148) (Packaging, Signing, Notarization, and Updater Plan):**
  1. Replace `electron-builder` in `.github/workflows/release.yml` with a bespoke packaging script that builds `Normie.app` (`dev.normie.app`, `CFBundleExecutable = Normie`), uses an empty `<dict/>` in `build/entitlements.mac.plist` (dropping `com.apple.security.cs.allow-jit`), signs inside-out with Developer ID (`--options runtime --timestamp`), notarizes & staples `Normie.app` **before** building `Normie-<version>-arm64-mac.zip` (via `ditto -ck --keepParent`) and `Normie-<version>-arm64.dmg` (via `hdiutil`), then notarizes and staples the `.dmg`.
  2. Decide between a **custom Rust updater** (using `renamex_np(RENAME_SWAP)` + `flock` and preserving `src/main/updates.ts` UX + `stubUpdateFeed` smoke tests) vs **Sparkle 2** (`Sparkle.framework` + `appcast.xml` + EdDSA), and decide whether `v0.2.0` should include the temporary `Contents/Frameworks/Squirrel.framework/Resources/ShipIt` relaunch trampoline for seamless `v0.1.x` -> `v0.2.0` auto-relaunch.
- **For [#147](https://github.com/xchrisbailey/normie/issues/147) (Data-Folder Continuity & Keychain Migration):**
  1. Preserving `CFBundleIdentifier = dev.normie.app` and Team ID `5U2B7W5F39` preserves Keychain continuity for `"normie Safe Storage"` (`account = "normie"`).
  2. Rust `v0.2.0` can decrypt existing `SafeStorageSecrets` `.bin` files directly using the documented `v10` / `PBKDF2-HMAC-SHA1("saltysalt", 1003)` / `AES-128-CBC` format before optionally migrating secrets to native macOS Keychain items.

---

## Primary Sources

- Normie repository files:
  - `.github/workflows/release.yml`
  - `package.json`
  - `build/entitlements.mac.plist`
  - `scripts/package.mjs`
  - `scripts/signing-identity.mjs`
  - `scripts/signing-cert.mjs`
  - `scripts/render-icon.mjs`
  - `src/main/updates.ts`
  - `src/main/update-feed.ts`
  - `src/main/index.ts`
  - `src/main/auth/electron-stores.ts`
  - `src/main/auth/accounts.ts`
- Installed signed Normie `v0.1.1` bundle (`/Applications/Normie.app`): `plutil -p`, `codesign -dvv`, `codesign -d -r-`, `codesign -d --entitlements -`
- macOS system WebKit & tools:
  - `codesign -d --entitlements - /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc`
  - `hdiutil create -help`, `iconutil --help`
- Apple Developer Documentation:
  - Hardened Runtime & Entitlements (`com.apple.security.cs.allow-jit`, `com.apple.security.network.client`)
  - Notarizing macOS software (`xcrun notarytool`, `xcrun stapler`)
  - TN3137: _On Mac keychain APIs and implementations_ (File-Based Keychain ACLs & partition lists vs. Data Protection Keychain)
- `anomalyco/rune` (`scripts/mac-app`, `scripts/mac-app.md`, `scripts/mac_app_bundle.py`, `scripts/mac_app_install.py`)
- `burtonageo/cargo-bundle` (`src/bundle/osx_bundle.rs`) and `tauri-apps/tauri` (`crates/tauri-bundler/src/bundle/macos/app.rs`, `sign.rs`, `dmg/mod.rs`)
- `electron/update.electronjs.org` (`src/updates.ts`, `src/asset-platform.ts`) and live endpoint `https://update.electronjs.org/xchrisbailey/normie/darwin-arm64/0.1.2`
- `Squirrel/Squirrel.Mac` (`Squirrel/SQRLUpdater.m`, `SQRLCodeSignature.m`, `SQRLZipArchiver.m`, `SQRLInstaller.m`, `SQRLShipItRequest.m`, `SQRLShipItLauncher.m`, `ShipIt-main.m`, `NSBundle+SQRLVersionExtensions.m`)
- `sparkle-project/Sparkle` (`README.markdown`, `Package.swift`, `Documentation/Security.md`) and `sparkle-project/sparkle-project.github.io` (`documentation/index.md`, `publishing/index.md`, `programmatic-setup/index.md`, `sandboxing/index.md`, `security-and-reliability/index.md`)
- `electron/electron` (`shell/browser/api/electron_api_safe_storage.cc`, `shell/browser/electron_browser_main_parts.cc`) and `chromium/chromium` (`components/os_crypt/async/browser/keychain_key_provider.mm`, `components/os_crypt/common/keychain_password_mac.mm`, `components/os_crypt/async/common/encryptor.cc`, `crypto/apple/keychain_v2.mm`)
