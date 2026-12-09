# Rune macOS Shell, Theming, and WKWebView Capabilities Audit

- **Ticket:** [xchrisbailey/normie#141](https://github.com/xchrisbailey/normie/issues/141) (Part of [#139](https://github.com/xchrisbailey/normie/issues/139))
- **Primary Source Audited:** `anomalyco/rune` @ rev [`3b22dcb52ce08243f6ebfe9daf6d42ba695efd27`](https://github.com/anomalyco/rune/tree/3b22dcb52ce08243f6ebfe9daf6d42ba695efd27) (and `fontique` `0.12.0` dependency in `crates/rune-text/Cargo.toml`)
- **Normie Baseline Inspected:** `src/main/index.ts`, `src/main/auth/*`, `src/renderer/Reader.tsx`, `src/renderer/MailFrame.tsx`, `src/renderer/SettingsPanel.tsx`, `src/renderer/styles.css`, `src/renderer/notify.ts`, `src/core/appearance.ts`

---

## Executive Summary

| Normie Capability                | Rune Support Status                                | Primary Rune API / Gap                                                                                                                                                                                                                                                                                            |
| -------------------------------- | -------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Application menu + shortcuts     | **Out of the box** (minor caveat)                  | `App::menu_item`, `AppHandle::set_menu`, `MenuItem::keys_first`, `App::standard_menus`. Caveat: `keys_first()` yields to `WinitView` only, not `WKWebView` first responder.                                                                                                                                       |
| Menu bar tray + live count       | **Out of the box**                                 | `rune::Tray`, `TraySpec::menu_on_primary_click`, `Tray::set_title` (uses monospaced digits), `Tray::set_menu`, `TrayEvent::MenuOpened`.                                                                                                                                                                           |
| Keychain secrets                 | **Out of the box** (keying design note)            | `rune::credentials::Credentials::system()` (`Security.framework`, one generic-password item per `service`, no tight macOS size cap). Key `service` per account (`com.normie.mail.<id>`).                                                                                                                          |
| Launch at login                  | **Out of the box** (`wasOpenedAtLogin` gap)        | `rune::login_item` (`SMAppService.mainAppService` on macOS 13+; `NotFound`/`Unsupported` unbundled). Missing `wasOpenedAtLogin` detection.                                                                                                                                                                        |
| Background life + Dock + OAuth   | **Out of the box**                                 | `App::keep_running`, `AppHandle::set_dock_icon(false/true)`, `App::on_reopen`, `rune::single_instance`, `App::on_open_url`, `Tx::open_url` + Rust loopback HTTP server.                                                                                                                                           |
| Notifications + thread click     | **Out of the box** (bundle required)               | `rune_notify::post`, `Notification::info("threadKey", key)`, `rune_notify::on_click`, `bring_to_front`. Requires signed `.app` bundle (`available()` is false unbundled).                                                                                                                                         |
| Bundled Geist + Katagami fonts   | **Format conversion required**                     | `AppSpec::fonts`, `AppSpec::families`, `Tx::set_font_families`, `Family::Named`. **Blocker:** `fontique`/`read_fonts` rejects `.woff2`; Normie must ship uncompressed `.ttf`/`.otf`.                                                                                                                              |
| Theme tokens & Settings controls | **Mixed (`rune-kit` + custom `El`/`Shape`)**       | `Switch`, `Select`, `Dialog`, `SegmentedControl` work; VS Code themes need Normie's own token struct, `ThemeSettings` 2D grid needs custom `El`, diagonal tile previews need `Shape`, and `Text size` needs custom `El` or `headless::Segmented`.                                                                 |
| `WKWebView` Reader               | **Host provided; WebKit bridge is custom `objc2`** | `rune::NativeView` handles `NSView` layout, clip, corner radius, `Tab` loop, and KVO first-responder sync. Normie must write a thin `objc2`/`objc2-web-kit` `WKWebView` bridge (`WKScriptMessageHandler`, `WKNavigationDelegate`, CSP reload, `Esc`/shortcut forwarding, and optional `scrollWheel:` forwarding). |

---

## 1. Application Menu (`App::menu_item` / `AppHandle::set_menu`)

### Normie Baseline

`src/main/index.ts:797-856` (`buildMenu`, `menuItems`) builds the macOS application menu (`About`, update items, `Services`, `Hide`, `Hide Others`, `Show All`, `Quit`), a custom `Edit` menu whose `Undo` (`⌘Z`) forwards `['edit.undo']` to the renderer (for Undo Send when not in a text field), registry-driven `Go`/`Thread`/`View` menus, and `windowMenu`. It rebuilds dynamically whenever `keymap.json` changes (`watchUserFiles`, line 778).

### Rune Audit

- **API shape:** Rune has no `App::menu(...)` builder; instead it exposes `App::menu_item(MenuItem<S>)` at startup (`crates/rune/src/native_menu/mod.rs:511`) and `AppHandle::set_menu(&self, items: impl IntoIterator<Item = MenuItem<S>>)` for full dynamic snapshot replacement (`crates/rune/src/native_menu/mod.rs:524-530`).
- **Dynamic items, checked state, submenus, separators:**
  - `MenuItem::with_action(title, impl Fn(&mut S, &mut Tx) + Send + Sync + 'static)` (`native_menu/mod.rs:193-201`) supports closure-captured dynamic data.
  - `MenuItem::submenu`, `MenuItem::separator`, `MenuItem::id`, `MenuItem::menu(title)`, `MenuItem::after(anchor)`, `MenuItem::enabled(bool)`, `MenuItem::checked(bool)`, `MenuItem::alternate()`, `MenuItem::dock()`, and `MenuItem::about(title, action)` (paired with `AboutPanel::show()` in `crates/rune/src/native_menu/about_panel.rs`) are all implemented.
  - On macOS (`crates/rune/src/native_menu/macos.rs:166-263`), `Native::set` constructs `NSMenuItem`s with `MenuTarget` (`runeMenuAction:` / `validateMenuItem:`), preserves AppKit/winit standard items (`default_macos::ensure`, `default_macos::add_standard`), and supports `after` anchors referencing native AppKit selectors like `"paste:"` or `"selectAll:"` (`native_menu/mod.rs:262-266`).
- **Shortcuts & `keys_first`:**
  - `MenuItem::key_equivalent(Shortcut)` sets layout-independent `NSMenuItem.keyEquivalent` + `keyEquivalentModifierMask` (`crates/rune/src/native_menu/key_equivalent.rs:27-53`).
  - `App::standard_menus()` (`crates/rune/src/app/options.rs:683-686`) installs standard Edit (`Undo ⌘Z`, `Redo ⇧⌘Z`, `Cut`, `Copy`, `Paste`, `Select All`, `Start Dictation`, `Emoji & Symbols`) and Window (`Minimize ⌘M`, `Zoom`, `Close ⌘W`, `Bring All to Front`) items (`native_menu/default_macos.rs:196-250`) and injects action handlers into `WinitView` (`native_menu/standard_macos.rs:108-156`) so keys still pass through Rune text fields and `on_key` first.
  - `MenuItem::keys_first()` (`native_menu/mod.rs:292`) defers menu key equivalents through `standard_macos::defer_event` (`native_menu/standard_macos.rs:86-103`). **Caveat:** `defer_event` checks `window.firstResponder().filter(|r| r.isKindOfClass(class))` where `class` is `WinitView` (line 87, 94). When a hosted `WKWebView` holds `firstResponder`, `defer_event` returns `false` and the menu item fires directly without reaching `WinitView`—which is actually desirable for global `⌘`-shortcuts, though custom `Undo` (`⌘Z`) inside an editable DOM element would need care if Normie ever uses `WKWebView` for compose (Normie's Reader is read-only).

### Verdict

**Works out of the box.** Store `AppHandle<S>` at startup (`App::init` or `App::handle()`) and call `handle.set_menu(...)` when `keymap.json` changes.

---

## 2. Menu Bar Tray (`rune::Tray` / `NSStatusItem`)

### Normie Baseline

`src/main/index.ts:359-387, 519-525` creates a template `Tray` icon (`trayTemplate.png`), sets live numeric title text beside the icon (`tray.setTitle(inboxCount ? \` ${inboxCount}\` : '')`), and dynamically rebuilds the context menu (`Open Normie`, disabled thread count, optional `Restart to Update`, `Start at Login`checkbox disabled when unpackaged,`Build <label>`, `Quit Normie`with`CommandOrControl+Q`).

### Rune Audit

- **API shape:** There is no `App::tray(...)` builder on `App`. Apps instantiate `rune::Tray::new(TraySpec, on_event)` on the main thread (e.g., in `App::init` or `App::on_ready`; `crates/rune/src/tray.rs:387`, `crates/rune/src/tray/macos.rs:572-575`). Dropping `Tray` removes the `NSStatusItem`; `tray::remove_all()` clears items on fast exit (`tray.rs:381-384`).
- **Live unread count text next to icon:**
  - `Tray::set_title(&self, title: impl Into<String>)` (`tray.rs:485-490`) is callable from any thread (dispatches via `platform::main_queue::on_main`).
  - `SystemStatusItem::new` (`crates/rune/src/tray/macos.rs:102-105`) explicitly sets `NSFont::monospacedDigitSystemFontOfSize_weight(bar_font_size, NSFontWeightRegular)` on `NSStatusBarButton`, preventing jitter when counts change.
  - `SystemStatusItem::set_title` (`tray/macos.rs:122-130`) switches between `NSCellImagePosition::ImageOnly` (when empty) and `NSCellImagePosition::ImageLeading` (when non-empty).
- **Dynamic tray menu & click behavior:**
  - `Tray::set_menu(&self, menu: Vec<TrayItem>)` (`tray.rs:394`) supports `TrayItem::action`, `TrayItem::check` (rendered via `NSMenuItem.state` checkmark), `TrayItem::submenu`, `TrayItem::Separator`, `.enabled(bool)`, and `.key_equivalent(Shortcut)` (sets `NSMenuItem` key equivalent hint, `tray/macos_menu.rs:224-237`).
  - By default, primary click sends `TrayEvent::Activate` and right/Control-click sends `TrayEvent::MenuOpened` before popping up the menu (`tray.rs:4-8`, `tray/macos.rs:270-309`).
  - Setting `TraySpec::menu_on_primary_click(true)` (`tray.rs:349-352`) attaches a persistent `NSMenu` with `NSMenuDelegate` (`menuNeedsUpdate:`) to `NSStatusItem` (`tray/macos.rs:318-352, 460-482`) so primary clicks open the menu immediately on mouse-down while firing `TrayEvent::MenuOpened` just before display—matching Electron's `Tray` + `setContextMenu` on macOS.
  - Template icon support: `TrayIcon::rgba(w, h, bytes).template(true)` sets `NSImage::setTemplate(true)` (`tray/macos_menu.rs:173`).

### Verdict

**Works out of the box.** Keep the `Tray` value alive in app state (or alongside `App::run`) and call `tray.set_title(...)` / `tray.set_menu(...)` from state updates or `TrayEvent::MenuOpened`.

---

## 3. macOS Keychain (`rune::credentials`)

### Normie Baseline

`src/main/auth/electron-stores.ts:9-54` (`SafeStorageSecrets`) encrypts OAuth `TokenSet` JSON (`accessToken`, `refreshToken`, `expiresAt` — ~300–1500 bytes) and IMAP passwords using Electron's `safeStorage` (one OS Keychain master key wrapping per-account `.bin` files in `userData/secrets`).

### Rune Audit

- **API & macOS implementation:** `rune::credentials::Credentials::system()` (`crates/rune/src/credentials.rs:156`) calls `Security.framework` (`SecItemUpdate`, `SecItemAdd`, `SecItemCopyMatching`, `SecItemDelete`) with `kSecClassGenericPassword` (`crates/rune/src/credentials/apple.rs:127-197, 244-261`).
- **Keying model:** One Keychain item per `kSecAttrService` (`apple.rs:1-2, 137`). `Credentials::write(service, account, secret)` stores `kSecAttrAccount` and `kSecValueData`; `read(service)` queries `kSecMatchLimitOne` returning `Credential { account, secret: Zeroizing<Vec<u8>> }` (`credentials.rs:103-122`); `delete(service)` passes `kSecMatchLimitAll` on macOS (`apple.rs:34-37, 187-191`) to clear duplicates.
- **Size limits:** Unlike Windows Credential Manager's 2,560-byte cap (`credentials.rs:76-77`), `apple.rs:78-98` imposes only `CFIndex::try_from(len)` (`isize::MAX`). macOS Keychain generic passwords easily accommodate Normie's OAuth JSON and IMAP credentials.
- **Thread safety & blocking:** `Credentials` is `Clone`, `Send`, and `Sync` (stateless `Store::System` unit variant; `credentials.rs:133-140`), and `Security.framework` is thread-safe. Calls **block** (may show Keychain unlock/access prompts) and must run off the UI thread (`credentials.rs:14-17`).
- **Headless / test isolation:** `Credentials::system()` automatically uses an in-memory `BTreeMap` under `cfg!(test)`, headless tooling (`--snap`/`--script`/`--tree`), `App::headless_runtime`, or `RUNE_CREDENTIALS=memory` (`credentials.rs:156-160, 280-286`).
- **Caveats for Normie:**
  1. **One item per `service`:** Sharing one `service` (e.g. `"dev.normie.app"`) across multiple accounts will overwrite prior accounts or fail with `errSecDuplicateItem` (`CredentialError::Failed`, `apple.rs:120-122, 394-398`). Normie must include the account ID in `service` (e.g. `dev.normie.app.account.<id>`), or store a single master encryption key under one service and keep encrypted blobs on disk (matching `SafeStorageSecrets`).
  2. **Keychain ACLs & unverified live status:** `apple.rs:143-151` omits `kSecAttrAccessible` and `kSecAttrAccessGroup`, and `credentials.rs:44-47` notes the macOS backend has only been tested behind the `KeychainOps` trait seam, not against a live Keychain. Live testing of code-signing ACL prompts across rebuilds/updates is required in #147.

### Verdict

**Works out of the box** for storage/retrieval; key `service` per account (or store a wrapping key) and verify live code-signed Keychain ACL prompts in #147.

---

## 4. Launch at Login (`rune::login_item`)

### Normie Baseline

`src/main/index.ts:334, 418-434, 867-869` defaults `openAtLogin` to `true` in `settings.json`, calls `app.setLoginItemSettings({ openAtLogin })` only when `app.isPackaged` (never registering dev builds), exposes get/set/toggle + packaged status to `GeneralSettings`, and checks `app.getLoginItemSettings().wasOpenedAtLogin` (line 334) so a login-launched instance stays hidden in the menu bar (`showWindow`, lines 534-536).

### Rune Audit

- **API & macOS implementation:** `rune::login_item::{status, enable, disable, set_enabled, open_settings}` (`crates/rune/src/login_item.rs:224-317`) uses `ServiceManagement.framework` on macOS 13+: `SMAppService.mainAppService` by default, `SMAppService.agentServiceWithPlistName:` when `LoginItemOptions::macos_agent_plist` is set, and `SMAppService.openSystemSettingsLoginItems` for `open_settings()` (`crates/rune/src/login_item/macos.rs:1-3, 256-367`).
- **Packaged vs dev behavior:** `LiveSmBackend::main_bundle_path` (`login_item/macos.rs:55-62, 291-306`) requires `NSBundle.mainBundle` to have both a non-empty `bundleIdentifier` and a `bundlePath` ending in `.app`. Unbundled dev binaries (`cargo run`) return `LoginItemStatus::NotFound` from `status()` and `Err(LoginItemError::Unsupported(...))` from `enable()` / `disable()` (`login_item/macos.rs:158-160, 180-184, 209-213`).
- **`RequiresApproval` handling:** Properly maps `SMAppServiceStatusRequiresApproval` (`2`) and `kSMErrorLaunchDeniedByUser` (`EPERM` = `1`) to `LoginItemStatus::RequiresApproval` (`login_item/macos.rs:13-19, 81-93`), letting Settings offer `login_item::open_settings()`.
- **Gap (`wasOpenedAtLogin`):** `rune::login_item` has **no** API to detect whether the current launch was initiated at login (`wasOpenedAtLogin`). Normie will either need:
  - a thin `objc2` helper checking LaunchServices/AppleEvent `kAEOpenApplication` `propAppleEventLaunchReason` (or `NSAppleEventManager.currentAppleEvent` launch descriptor), **or**
  - a bundled `Contents/Library/LaunchAgents/<id>.plist` carrying a static `--hidden` flag in `ProgramArguments` paired with `LoginItemOptions::macos_agent_plist(...)` (`login_item.rs:179-198`).

### Verdict

**Registration/status works out of the box** (with clean packaged `.app` gating and `RequiresApproval` -> System Settings); **`wasOpenedAtLogin` needs a LaunchAgent `--hidden` plist or a small `objc2` AppleEvent check.**

---

## 5. Background Lifecycle, Single Instance, and OAuth (`keep_running`, `single_instance`, `on_open_url`)

### Normie Baseline

- `src/main/index.ts:291-300, 347-357, 858, 897`: Closing the window hides it and hides the Dock icon (`app.dock?.hide()`); clicking the Dock icon (`activate`) or tray `Open Normie` calls `app.dock?.show()` and shows/focuses the window.
- `src/main/auth/google-oauth.ts:118-191`: Opens the Google OAuth URL in the system browser (`shell.openExternal`) and listens on an ephemeral `127.0.0.1:0` HTTP loopback server for the redirect, then calls `app.focus({ steal: true }); win?.focus()` (`src/main/index.ts:708-709`).

### Rune Audit

- **Background lifecycle (`App::keep_running` + `set_dock_icon` + `on_reopen`):**
  - `App::keep_running()` (`crates/rune/src/app/run.rs:30-33`) hides the window on close instead of quitting (`crates/rune/src/window/host/lifecycle/close.rs:199-233`), keeping the event loop, `Tray`, and background pollers alive. `App::windowless()` (`run.rs:22-26`) starts without opening a window at launch (useful for `openedAtLogin`).
  - `AppHandle::set_dock_icon(bool)` (`crates/rune/src/app/handle.rs:100`, `crates/rune/src/platform/macos.rs:111-117`) toggles `NSApplicationActivationPolicy::Regular` vs `Accessory` (hiding/showing the Dock icon and app menu; promoting back to `Regular` restores the menu bar via `native_menu::promote_default_menu`). Note: `keep_running()` alone does **not** hide the Dock icon on window close—Normie should call `handle.set_dock_icon(false)` inside `App::on_close` and `handle.set_dock_icon(true)` before `handle.open()`.
  - `App::on_reopen` (`crates/rune/src/app/hooks.rs:366-369`) fires on Dock click / Finder reopen / Spotlight reopen, and by default automatically restores/shows the last hidden window (when not in `Accessory` policy).
- **Single instance (`rune::single_instance`):**
  - `rune::single_instance(id)` (`crates/rune/src/open_url/instance.rs:73-95`): On macOS inside a `.app` bundle (`relaunch::bundled()`), Launch Services guarantees single-process delivery so `single_instance` returns `true` immediately; outside a bundle (`cargo run`), it claims a per-user Unix socket in `/tmp/rune-<uid>` to forward secondary launch links/args (`instance.rs:38-43, 86-89`).
- **Incoming URLs (`App::on_open_url`) vs OAuth loopback:**
  - `App::on_open_url` (`crates/rune/src/app/hooks.rs:452-455`) installs `RuneOpenUrlHandler` on `NSAppleEventManager` for `kInternetEventClass`/`kAEGetURL` (`'GURL'`) (`crates/rune/src/open_url/incoming.rs:447-662`), buffering launch-time links until `AppHandle::update` delivers them. Requires `CFBundleURLTypes` in `Info.plist`.
  - **OAuth loopback:** Outgoing browser launch uses `Tx::open_url` / `Tx::open_url_then` (`crates/rune/src/open_url.rs:102, 303-314`), which calls `NSWorkspace.sharedWorkspace.openURL:` (allowing `http:`, `https:`, `mailto:`). Running a Rust loopback HTTP listener (`std::net::TcpListener` / `tiny_http` / `hyper` on `127.0.0.1:0`) mirrors `google-oauth.ts` directly and needs **no** custom URL scheme or `on_open_url` (and works identically in dev unbundled runs and packaged `.app` builds). When the loopback receives the code, call `app_handle.open()` to bring Normie back to the foreground. (`App::on_open_url` remains available if Normie later registers `mailto:` or `normie://` deep links.)

### Verdict

**Works out of the box.** Keep Google Desktop OAuth on loopback HTTP (`127.0.0.1:0`) + `Tx::open_url` + `AppHandle::open()`, and wire `set_dock_icon(false)` in `App::on_close`.

---

## 6. Native macOS Notifications (`rune-notify`)

### Normie Baseline

`src/main/index.ts:634-644` and `src/renderer/notify.ts` post `new Notification({ title, body })` with a thread key; clicking the notification calls `openWindow()` and sends `open-thread` with `n.key` to open that Thread.

### Rune Audit

- **Backend & `.app` bundle gate:** `rune-notify` uses `UNUserNotificationCenter` (`crates/rune-notify/src/lib.rs`, `crates/rune-notify/src/mac.rs`). `rune_notify::available()` calls `mac::bundled()`, checking `NSBundle.mainBundle.bundleIdentifier != nil && bundlePath.endsWith(".app")` (`mac.rs:37-46`). Outside a `.app` bundle, `available()` is `false` and `post()` returns `false`.
- **Foreground presentation & sound:** `RuneMacNotificationDelegate` implements `userNotificationCenter:willPresentNotification:withCompletionHandler:` (`mac.rs:344-364`) returning `UNNotificationPresentationOptionList | Banner` (`(1 << 3) | (1 << 4)`), so banners display even when Normie is in front. `Notification::sound(bool)` defaults to `false` (silent).
- **Click callback & Thread routing:**
  - `Notification::new(id, title).body(body).info("threadKey", key)` (`lib.rs:79-92`) stores key-value strings in `UNMutableNotificationContent.userInfo` (`mac.rs:194, 271-279`).
  - `rune_notify::on_click(|click| { ... })` (`lib.rs:540-565`) installs `RuneMacNotificationDelegate` (`userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:`, `mac.rs:332-342, 366-399`) and delivers `Click { id, info }` (including cold-launch notification clicks when installed at launch).
  - Because `did_receive` runs on `UNUserNotificationCenter`'s internal queue (`mac.rs:333`), the callback should invoke `app_handle.set_dock_icon(true); app_handle.open(); app_handle.update(move |s, tx| s.open_thread(&key, tx));` (note `rune_notify::bring_to_front()` in `mac.rs:412-431` calls `NSWindow` directly on the caller's thread and assumes main thread, so using `AppHandle::open()` + `AppHandle::update(...)` is thread-safe).

### Verdict

**Works out of the box** for packaged/signed `.app` builds (dev runs must either bundle `.app` or skip native posting gracefully when `!rune_notify::available()`).

---

## 7. Bundled Custom Fonts (`Geist` Variable + `Katagami` Multi-Face)

### Normie Baseline

`src/core/appearance.ts:4-12` and `src/renderer/styles.css:4-85, 121-140` bundle:

- **Geist** (`sans`, `serif`, `mono`): `@fontsource-variable/geist` (`Geist Variable`), `src/renderer/fonts/GeistSerifVF.woff2` (`Geist Serif`), `@fontsource-variable/geist-mono` (`Geist Mono Variable`).
- **Katagami** (`sans`, `round`, `text`, `serif`, `mono`): 10 `.woff2` files in `src/renderer/fonts/katagami/`—each of `Katagami Sans`, `Katagami Round`, `Katagami Text`, `Katagami Serif`, and `Katagami Mono` as separate Roman and Italic variable `.woff2` files.

### Rune Audit

- **Registration & switching API:**
  - `AppSpec::fonts: &'static [&'static [u8]]` and `AppSpec::families: (&'static str, &'static str)` (`crates/rune/src/tooling.rs:31-32`) register embedded font slices into `TextSystem::new_isolated` (`crates/rune-text/src/system/fonts.rs:73-82`).
  - `Tx::set_font_families(sans, mono)` (`crates/rune/src/el/tx/appearance.rs:66`) updates `Family::Sans` / `Family::Mono` across windows at runtime (`crates/rune-text/src/fonts/families.rs:36-43, 160-169`).
  - `Family::Named(&'static str)` (`crates/rune-core/src/tok.rs:33`) selects additional registered families (e.g., Serif, Round, Text) per element, and `TextStyle { weight, italic, .. }` (`tok.rs:62-98`) handles variable `wght` axes and separate Roman/Italic faces under one family name.
  - If any static-cut faces have non-standard `OS/2` weight classes, `rune_text::face_weights::set_face_weights` (`crates/rune-text/src/fonts/face_weights.rs:14-28`) remaps weight ranges.
- **CRITICAL BLOCKER — `.woff2` is unsupported:**
  - `crates/rune-text/src/fonts/full_faces.rs:141` explicitly states `add_font` _"Accepts raw font file bytes (TTF, OTF, TTC, or variable fonts)"_.
  - `TextSystem` registers fonts via `fontique::Collection::register_fonts` -> `fontique::scan::scan_memory_impl` -> `read_fonts::FileRef::new(data)` (`fontique-0.12.0/src/scan.rs:181`), which only parses raw SFNT (`ttf`, `otf`, `ttc`) and silently skips WOFF2 (`wOF2`) containers.

### Verdict

**Variable axes, multi-face Roman+Italic families, and runtime family switching work out of the box—but Normie MUST convert/bundle `.ttf` or `.otf` font files instead of `.woff2`.** (Note: uncompressed variable `.ttf`/`.otf` blobs will also increase binary size compared to `.woff2`; check `include_bytes!` size impact or load non-default families lazily via `rune_text::add_font` off the UI thread, `crates/rune-text/src/fonts/full_faces.rs:159`.)

---

## 8. `rune::Theme` / `rune-kit` vs Custom Controls

### Normie Baseline

- `src/core/vscode-theme.ts` + `src/renderer/theme-tokens.ts` parse VS Code color theme JSON files (bundled + watched `userData/themes/` folder) into ~20 semantic tokens (`--ground`, `--fg`, `--fg2`, `--fg3`, `--line`, `--line2`, `--accent`, etc.) and resolve `System`/`Light`/`Dark` modes.
- `src/renderer/SettingsPanel.tsx` uses `@ui-sdk/react` `Tabs`, `Button`, `SegmentedControl` (including custom-sized `"A"` glyphs for `Text size`), `Switch`, `Select`, and a 2D `Listbox` grid of `ThemePreview` tiles split diagonally via `clip-path: polygon(100% 0, 100% 100%, 0 100%)` (`src/renderer/styles.css:1894`).

### Rune Audit

- **`rune::Theme` (`crates/rune-core/src/theme.rs:29-192`):**
  - Parses Rune's own `{ "palette": ..., "light": ..., "dark": ..., "numbers": ..., "blend": { "mode": "srgb", "over": ... } }` JSON format (`Theme::from_json`, `Theme::from_value`). It does **not** parse VS Code theme JSON natively.
  - Because `rune::Theme` explicitly says _"Apps resolve the tokens they use once into their own typed struct; the framework bakes in no brand"_ (`theme.rs:2-3`), Normie should port `vscode-theme.ts` + `theme-tokens.ts` to a Rust `ThemeTokens` struct (and notify watcher on `themes/`), optionally feeding `AppHandle::set_color_scheme(ColorScheme)` (`crates/rune/src/app/handle.rs:121`) so native macOS menus, titlebar traffic lights, and `NSOpenPanel`/`NSSavePanel` match Light/Dark/System.
- **`rune-kit` controls (`crates/rune-kit/src/lib.rs`) vs Normie `SettingsPanel.tsx`:**
  - `rune_kit::Switch` (`crates/rune-kit/src/controls/switch.rs`): **Out of the box.** Native macOS 27 `NSSwitch`-style pill (`Switch::new(checked).label(...).description(...).on_toggle(...)`).
  - `rune_kit::Select` (`crates/rune-kit/src/overlays/select.rs`): **Out of the box.** Trigger + floating listbox via `rune_kit::root` with checkmark, Escape dismissal, and modal focus return.
  - `rune_kit::Dialog` (`crates/rune-kit/src/overlays/dialog.rs`): **Out of the box.** Modal (focus trap, scrim, Escape) or non-modal (`Dialog::modal(false)`), movable/resizable.
  - `rune_kit::SegmentedControl` (`crates/rune-kit/src/controls/segmented.rs`): **Mostly out of the box.** Supports text labels, `Icon`s, `as_tabs`, and sliding raised indicator. **Gap:** Normie's `Text size` row draws `"A"` at 12..16 px per segment (`SettingsPanel.tsx:195-199`), whereas `SegmentedControl` takes plain string labels + optional `Icon`s (not arbitrary per-segment `El`s). Build that row with `rune_headless::Segmented` (`crates/rune-headless/src/segmented.rs`) or a small custom `El` control.
  - **2D Theme Tile Grid (`ThemeSettings`):** `rune_kit::List` (`crates/rune-kit/src/containers/list.rs`) and `PopupList` (`crates/rune-kit/src/overlays/popup_list.rs`) are vertical single-column lists (`VERTICAL_ROLES` in `crates/rune/src/runtime/input/focus/mod.rs:13`). Normie's responsive multi-column grid with Left/Right/Up/Down tile navigation (`SettingsPanel.tsx:303-318`) should be a custom `El` grid with `El::focus_group()` + `on_key`.
  - **Diagonal split `ThemePreview` (`clip-path: polygon(...)`):** `El` supports `clip_rounded`, `clip_corners`, `clip_soft`, and `cutout_circle` (`crates/rune/src/el/visuals/paint.rs:546-606`), with **no arbitrary polygon `clip_path` for child `El`s**. However, `ThemeMini` (`SettingsPanel.tsx:391-414`) is purely miniature rectangles, dots, and rounded bars—renderable crisply with `rune_core::shape::Shape` (`crates/rune-core/src/shape.rs:142`) via `El::shape_with` (`paint.rs:329`), clipping the dark variant's miniature primitives to the lower-right triangle `(w,0)->(w,h)->(0,h)` inside `El::clip_rounded`.
  - **Theming `rune-kit`:** `rune-kit` reads every color/radius/font from `Kit` (`crates/rune-kit/src/tokens/kit.rs:23`), so Normie can either populate a `Kit` from its VS Code `ThemeTokens` or write lightweight custom `El` components using `rune-headless` state machines.

### Verdict

**`Switch`, `Select`, `Dialog`, and standard `SegmentedControl` work out of the box** (with a `Kit` adapter from VS Code tokens); **VS Code theme parsing, the 2D Theme grid, the `Text size` variable-font-size segmented row, and the diagonal `ThemePreview` (`Shape`) are custom Rust/Rune UI** (pure safe Rust, no `objc2`).

---

## 9. `rune::NativeView` + `WKWebView` Bridge (Reader)

### Normie Baseline

`src/renderer/Reader.tsx` renders native-style toolbar/subject/blocked-images bar around `src/renderer/MailFrame.tsx`, which hosts a sandboxed `iframe` (`sandbox="allow-same-origin"`) with:

- `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:{remote ? ' https: http:' : ''}; font-src data:; media-src 'none'">` (rebuilt when `remote` or `theme` changes);
- Per-message open Shadow DOM isolation;
- Attachment `[data-attachment="open|save:<id>:<idx>"]` button click interception;
- `<a href>` click interception opening `http:`/`https:`/`mailto:` in the system browser (`window.normie.openLink`);
- `keydown` forwarding from the iframe to `window` so `Esc`, `I`, `⇧I`, `r`, `e`, `Space`, etc. drive the app.

### Rune Audit — What `rune::NativeView` Provides Out of the Box

In `crates/rune/src/native_view/mod.rs` and `crates/rune/src/native_view/macos/` (`mod.rs`, `backend.rs`, `views.rs`, `focus.rs`, `watch.rs`):

1. **View hierarchy & auto-sizing (`views.rs:78-350`, `backend.rs:64-109`):** Creates `RuneNativeViewClip` (`ClipView`) -> `RuneNativeViewContainer` (`ContainerView`, exposed via `HasWindowHandle::window_handle` -> `AppKitWindowHandle`) flanked by two zero-size `RuneNativeViewTabStop` sentinels. `ContainerView` automatically sets `NSViewWidthSizable | NSViewHeightSizable` and resizes every direct subview (`WKWebView`) to `container.bounds` on `layout`, `setFrameSize:`, and `didAddSubview:`.
2. **Metal/CATransaction sync (`macos/mod.rs:187-314`, `backend.rs:259-300`):** Synchronizes frame, ancestor/scroll rectangular clip (`clip_frame` vs `inner_frame`), `CALayer.cornerRadius` / `kCACornerCurveContinuous`, `alphaValue`, `hidden`, z-order (`HOST_Z_POSITION = 2.0` above `CAMetalLayer`), and modal/inert suppression (`hitTest:` + `accessibilityIsIgnored` disabled behind `El::modal` or inside `El::inert`) inside the same action-disabled `CATransaction` as Metal.
3. **Tab & click-in focus sync (`macos/focus.rs:226-443`, `macos/watch.rs:194-226`):**
   - `Tab` / `Shift+Tab` into `NativeView` calls `selectKeyViewFollowingView:` / `selectKeyViewPrecedingView:` so `WKWebView` focuses its first/last focusable DOM node, and `RuneNativeViewTabStop` catches tabbing out (`PlatformFocusEvent::TabbedOut`).
   - `FirstResponderWatch` (KVO on `NSWindow.firstResponder`) emits `PlatformFocusEvent::ClickedIn` when the user clicks inside `WKWebView`, and `events/window/mod.rs:144-149` calls `schedule_reclaim_on_rune_press()` when clicking outside back onto Rune UI.

### Gaps Requiring Thin `objc2` / `objc2-web-kit` Wrappers in Normie

Rune contains **no** `WKWebView` or `WebKit` wrapper (`WKWebView` appears only in `native_view/macos/focus.rs` comments). Normie must build a small `objc2` / `objc2-web-kit` module (~200–350 LOC, prototyped in #146):

1. **`WKScriptMessageHandler` (JS -> Rust bridge):**
   - Register a message handler on `WKUserContentController` (e.g., `normie`) via a `define_class!` `NSObject` implementing `WKScriptMessageHandler` (`userContentController:didReceiveScriptMessage:`) to receive attachment button actions (`open`/`save`), `keydown` events, and optional height/scroll signals.
   - Wake the Rune event loop from the handler via `AppHandle::update(...)` or `Waker`.
   - Break the retain cycle by calling `removeScriptMessageHandlerForName:` on teardown (since `WKUserContentController` retains handlers strongly).

2. **`WKNavigationDelegate` + `WKUIDelegate` (link & navigation lockdown):**
   - `MailFrame` must never navigate to arbitrary URLs or open popups. Implement `webView:decidePolicyForNavigationAction:decisionHandler:` allowing only the initial `loadHTMLString:baseURL:` (`about:blank` / `WKNavigationType::Other`), and for `WKNavigationType::LinkActivated` (or any `http:`/`https:`/`mailto:` URL) cancel navigation and open externally via `NSWorkspace` (or `AppHandle::update` -> `Tx::open_url`), dropping all other schemes (`file:`, `javascript:`, etc.).
   - Implement `WKUIDelegate` `webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:` returning `nil` (and forwarding `target="_blank"` `http:`/`https:`/`mailto:` links externally).

3. **CSP remote-image reload & script isolation:**
   - Reload via `loadHTMLString:baseURL:` when `remote` (`imagesAllowed`) or theme tokens change, embedding `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:{remote ? ' https: http:' : ''}; font-src data:; media-src 'none'">` (mirroring `MailFrame.tsx:14-15`).
   - Optionally reinforce blocking with `WKContentRuleList` or `WKWebpagePreferences.allowsContentJavaScript = false` + `WKContentWorld::defaultClientWorld()` for Normie's own injected `WKUserScript` (isolated world scripts execute even when page `<script>` is forbidden by CSP/preferences—verify exact WebKit behavior in #146).

4. **Focus / first-responder & `Escape` handoff:**
   - **Verified behavior:** While `WKWebView` holds `window.firstResponder`, AppKit sends `keyDown:` directly to `WKWebView`, **bypassing** Rune's `App::on_key_capture`, `El::on_escape`, `AppSpec::on_key`, and `MenuItem::keys_first` (`native_menu/standard_macos.rs:94` explicitly gates on `WinitView` being `firstResponder`). `NativeView` only intercepts `Tab`/`Shift+Tab` via `TabStopView`.
   - **Fix:** Attach an isolated-world `WKUserScript` `keydown` listener (mirroring `MailFrame.tsx:167-181`) posting non-input keys (`Escape`, `i`/`I`, `r`, `e`, `Space`, etc.) to `WKScriptMessageHandler`, and/or subclass `WKWebView` overriding `cancelOperation:` (`Esc`) / `performKeyEquivalent:` to notify Rust (and when closing the Reader, unmounting `El::native_view` or calling `Tx::focus` causes `NativeViewFocus::reconcile` -> `ResponderCommand::Reclaim` to restore `firstResponder` to `WinitView`).

5. **`ScrollView` wheel forwarding:**
   - **Verified behavior:** `ContainerView::hitTest:` (`native_view/macos/views.rs:341-349`) returns the hosted `WKWebView` above `WinitView`'s `CAMetalLayer`, and `native_view` has **no** built-in `scrollWheel:` forwarding back to Rune.
   - **Design options:**
     - **Option A (Recommended, matches Normie today):** Keep `Reader`'s toolbar, `<h1>` subject, and `images-bar` in Rune above a flex-sized `El::native_view(&slot)` (matching `.reader` + `.mail-frame { flex: 1 }` in `styles.css:1337-1386`). `WKWebView` owns its own internal scrolling with **zero** `scrollWheel:` forwarding needed.
     - **Option B (If `WKWebView` sits inside a Rune `El::scroll`):** Subclass `WKWebView` and override `scrollWheel:` to forward `NSEvent`s to `WinitView` (`window.contentView`) when `WKWebView` shouldn't scroll itself (or at scroll bounds).

---

## Implications for Downstream Tickets

- **#146 (WKWebView Reader Prototype):** Must validate `WKContentWorld::defaultClientWorld` + `allowsContentJavaScript = false` + `<meta http-equiv="Content-Security-Policy">`, `WKNavigationDelegate` + `WKUIDelegate` link interception, `WKScriptMessageHandler` for attachments + `Escape`/single-key Reader shortcuts while keeping `⌘C` selection copy intact, and Option A layout (internal `WKWebView` scrolling).
- **#147 (Data-folder & Keychain Migration):** Key `Credentials::system()` per account (`service`), verify live signed `.app` Keychain ACL behavior (since Rune's macOS Keychain backend is untested against a live Keychain), and preserve `wasOpenedAtLogin` parity if auto-start remains hidden.
- **Asset pipeline:** Decompress bundled Geist + Katagami `.woff2` fonts to `.ttf`/`.otf` before embedding via `AppSpec::fonts` / `rune_text::add_font`.
