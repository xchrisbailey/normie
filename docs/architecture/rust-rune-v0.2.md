# Normie Rust + Rune Architecture Spec (`v0.2.0`)

Consolidated implementation spec for rebuilding Normie in Rust + `anomalyco/rune` (Apple Silicon macOS first), delivering full feature parity with Electron `v0.1.3` and cutting over to `main` for `v0.2.0`.

Supersedes Electron runtime selection via [ADR-0004](../adr/0004-rust-and-rune.md) while preserving [ADR-0002 (No server backend)](../adr/0002-no-backend.md) and [ADR-0003 (Gmail over IMAP)](../adr/0003-gmail-over-imap.md). Domain vocabulary follows [`GLOSSARY.md`](../../GLOSSARY.md).

---

## 1. Workspace Layout and CI

_(Cutover complete: `main` now runs the Rust + Rune workspace; legacy Electron `v0.1.x` is archived at tag `v0.1.3`.)_

- **Root Cargo workspace (`Cargo.toml`):**
  - `crates/normie-core/` — SQLite schema & queries, `Split`/filter evaluation, domain types, `Theme`/config/keymap/snippet loaders, HTML/CSS sanitizer, MIME builders, and Electron `safeStorage` decryption.
  - `crates/normie-sync/` — `MailProvider` trait, vendored `async-imap` IMAP sync + `IDLE`, `mail-send` SMTP transport, OAuth2 PKCE loopback flow, and Tokio sync/scheduler runtime.
  - `crates/normie-app/` — Rune UI, grouped `Theme` + `Color Mode` engine, pure `TextEdit` composer, `WKWebView` Reader bridge, macOS menus/tray/notifications/login item, Keychain migration, and self-updater.
  - `crates/normie-bundle/` — macOS `.app` / `.dmg` packager, signer, notarizer, and `ShipIt` trampoline.
  - `crates/normie-bench/` — 100k-message performance and memory budget harness.
  - `crates/normie-tear/` — `tear-host` model-based tests (`triage-sync`, `outbox-scheduler`, `draft-sync`).
  - `vendor/async-imap/` — vendored `async-imap` `0.12` + `imap-proto` patches (`X-GM-THRID`, `APPENDUID`, `COPYUID`, `ENABLE QRESYNC`).
  - `assets/fonts/` (decompressed Geist & Katagami `.ttf`/`.otf`) and `assets/themes/` (grouped VS Code JSON themes).
- **CI:** `.github/workflows/verify.yml` runs on `main` pushes and PRs (`cargo fmt --check`, `cargo clippy`, `cargo test --workspace`, `normie-app --smoke`, and `normie-bench --release --smoke`). `.github/workflows/release.yml` handles signed/notarized macOS builds on `v*` tags and packaging PRs. Rune commit bumps happen in isolated bump PRs.

---

## 2. Mail Protocol, MIME, and HTML Sanitization

- **Single abstraction:** `MailProvider` trait driving Gmail IMAP capabilities (`X-GM-THRID`, `X-GM-LABELS`, `X-GM-RAW`, `CONDSTORE`) and iCloud/generic IMAP/SMTP capabilities behind capability flags.
- **Pure-`rustls` Tokio stack:**
  - **IMAP:** Vendored `async-imap` `0.12` (4 fixes in `vendor/async-imap`: `X-GM-THRID`, `APPENDUID`, `COPYUID`, `ENABLE QRESYNC`), UID diffing for deletions when `QRESYNC` is absent (Gmail), `CONDSTORE` incremental flag sync, and `IDLE` watch loop.
  - **SMTP:** `mail-send` `0.7` building raw RFC 5322 via `mail-builder` (`pulldown-cmark` Markdown → HTML on send) and passing explicit SMTP envelope recipients so `Bcc:` headers never leak.
  - **MIME parsing:** `mail-parser` for headers, multipart parts, `text/plain` extraction, inline `cid:`/`data:` assets, and attachments.
  - **OAuth2:** `reqwest` + `std::net::TcpListener` loopback redirect handler + Google Desktop OAuth client loaded from `NORMIE_GOOGLE_CLIENT` or `~/.config/normie/google-oauth-client.json`.
- **Sanitizer (`html5ever` + `cssparser`):** Strips `<script>`, inline event handlers (`on*`), `<iframe>`/`<object>`/`<embed>`, unsafe URI schemes (`javascript:`, unexpected schemes), and hostile CSS (`position: fixed`, unsafe `url(...)`) before HTML ever reaches `WKWebView`.

---

## 3. Concurrency, SQLite Access, and Background Sync

- **Single-process architecture:**
  - **Main thread:** Exclusively `rune` event loop, UI rendering, input/focus routing, and `WKWebView` `NativeView` management.
  - **Background Tokio runtime:** One sync + `IDLE` task per `Account`, plus one unified scheduler (`tokio::time::sleep_until` + `Notify`) waking for `Snooze`, `Reminder`, and `Outbox` (`Send Later` + undo-send hold window).
  - **Tray persistence:** Uses `App::keep_running` so scheduled `Snooze`, `Reminder`, and `Outbox` jobs continue firing when the main window is closed ([ADR-0002](../adr/0002-no-backend.md)).
- **SQLite WAL discipline:**
  - 1 dedicated writer actor (single serialized transaction queue) + 1 read-only worker connection (`journal_mode = WAL`, `foreign_keys = ON`, `synchronous = NORMAL`).
  - Runs `PRAGMA shrink_memory` after 5s of query idle to keep RSS tight.
  - Direct SQLite query on launch populates the `Unified Inbox` (Electron's `snapshot.json` is ignored and retired).
- **Prefetch & file watching:**
  - Background 32-`Thread` LRU cache holds pre-sanitized Reader HTML for selected/adjacent `Thread`s so `j`/`k`/open feel instantaneous.
  - `notify` filesystem watcher (100ms debounce) hot-reloads `settings.json`, `splits.json`, `keymap.json`, `snippets.json`, and user `themes/*.json`.

---

## 4. Embedded `WKWebView` Reader Security & Focus Handoff

Architecture validated in the [WKWebView Reader prototype](https://github.com/xchrisbailey/normie/issues/146) (`spikes/rune/`):

- **No arbitrary page JS:** `WKWebpagePreferences.setAllowsContentJavaScript(false)`.
- **Isolated script bridge:** Inject our Shadow DOM / click / key bridge (`WKUserScript`) and register `WKScriptMessageHandler` (`normie`) strictly in `WKContentWorld::defaultClientWorld()`, removing handlers via `removeScriptMessageHandlerForName:contentWorld:` on `Drop`.
- **Per-message Shadow DOM:** Render each message inside `<template class="msg-html-template">` cloned into `host.attachShadow({ mode: 'open' })` so message styles cannot bleed across messages or into the Reader chrome.
- **Strict CSP & remote-image toggle:**
  ```text
  default-src 'none'; style-src 'unsafe-inline'; img-src data:{remote ? ' https: http:' : ''}; font-src data:; media-src 'none'
  ```
  Defaults to blocking remote images; pressing `i` unlocks the active `Thread`, and pressing `Shift+I` unlocks permanently for that sender address, triggering a clean CSP reload.
- **External-only link policy:** `WKNavigationDelegate` (`decidePolicyForNavigationAction:`) + `WKUIDelegate` (`createWebViewWithConfiguration:...` for `target="_blank"`) permit only initial `about:blank` document load; `https:`, `http:`, and `mailto:` open externally via Rune `Tx::open_url`; `file:`, `javascript:`, and unexpected schemes are cancelled and logged cleanly.
- **Attachments, keyboard handoff, and AppKit Z-order:**
  - `e.composedPath()` captures `[data-attachment="open|save:<msgId>:<index>"]` clicks inside Shadow DOM roots.
  - Non-editing keys (`j`, `k`, `i`, `I`, `e`, `r`, `Escape`, `Space`, `Shift+Space`, `Cmd+K`) cross back to Rune via `WKScriptMessageHandler` + local `NSEvent` `Escape` monitor, leaving text selection and `Cmd+C`/`Cmd+A` native in WebKit.
  - Whenever Rune modal overlays (such as Command Palette) open above the `CAMetalLayer`, unmount/hide `NativeView` and call `makeFirstResponder:` back to Rune's content view (`resign_focus()`) so overlays render cleanly on top and capture typing immediately.

---

## 5. Rune UI, Themes, Composer, Snippets, and Contacts

- **UI primitives:** Build Normie's keyboard-first components directly on `rune` (`col`, `row`, `el`, `text`, `text_input`, `virtual_rows`) for crisp control over virtualized inbox rows, row height, badges, and key focus.
- **Grouped `Theme` & `Color Mode`:**
  - Bundle decompressed Geist, Geist Mono, and Katagami `.ttf`/`.otf` fonts in `assets/fonts/`.
  - Reuse the exact grouped VS Code theme JSON format and 3-way `Color Mode` (`System`, `Light`, `Dark`) logic, including diagonal split light/dark preview tiles in the Theme picker and live reload for `themes/*.json`.
- **Composer, Snippets, Contacts (`TextEdit`):**
  - Compose, Reply, Reply All, and Forward run purely in Rune `TextEdit` (Markdown converted to clean HTML on send via `pulldown-cmark`).
  - Preserves `Identity` auto-selection matching the recipient address, SQLite-backed Contacts autocomplete on To/Cc/Bcc chips, Snippets expansion, macOS file picker + Rune drag-and-drop attachments, `Send Later` + undo-send `Outbox` window, and debounced SQLite draft autosave.
- **Desktop shell:** Rune native macOS app menu + dynamic shortcuts, menu-bar tray with unread badge, native notifications opening the target `Thread` on click, and `SMAppService` launch-at-login.

---

## 6. Data Continuity & Keychain Migration (`v0.1.x` → `v0.2.0`)

- **User data path:** Reuse exact `~/Library/Application Support/normie` (lowercase `normie`, matching Electron `app.getPath('userData')` on both case-insensitive and case-sensitive APFS), preserving:
  - `normie.sqlite` (`NORMIE_DB` override honored)
  - `accounts.json`, `settings.json`, `splits.json`, `keymap.json`, `snippets.json`, `themes/*.json`
  - `NORMIE_GOOGLE_CLIENT` / `~/.config/normie/google-oauth-client.json`
  - Electron `snapshot.json` is ignored cleanly.
- **SQLite schema continuity:** Preserve all 38 existing migrations verbatim (`PRAGMA user_version = 38` as of `v0.1.3`) in `normie-core`. Any Rust additions start at migration `39+` (additive-only). On startup, refuse cleanly if `PRAGMA user_version > MIGRATIONS.len()`, and reset interrupted `outbox` rows from `'sending'` to `'queued'`.
- **Silent one-time Keychain migration:**
  - Retaining `CFBundleIdentifier = dev.normie.app` and Developer ID Team `5U2B7W5F39` preserves ACL continuity for Electron's `"normie Safe Storage"` / `"normie"` entry in `login.keychain-db`.
  - On first launch of `v0.2.0`, for each `Account` missing a native Rust secret: read `"normie Safe Storage"` (`account = "normie"`), derive the 16-byte key via `PBKDF2-HMAC-SHA1(password, salt = b"saltysalt", 1003)`, strip `"v10"`, decrypt `secrets/<base64url(id)>.bin` with `AES-128-CBC` (IV = `0x20` × 16), and store the secret per-`Account` via `rune::credentials::Credentials::system()` using `service = "dev.normie.app.account.<accountId>"`.
  - Leave `.bin` files untouched in `v0.2.0` so downgrading back to `v0.1.x` works cleanly; fall back to `status = needs-sign-in` only if decryption fails.
  - Validate signed-binary Keychain ACL behavior in the live cutover gate (falling back directly to `security-framework` if `rune::credentials` hits unexpected macOS prompts).

---

## 7. macOS Packaging, Signing, Notarization, and Self-Update

- **Repo-owned `.app` bundler (replacing `electron-builder`):**
  - Assembles `Normie.app` (`CFBundleIdentifier = dev.normie.app`, `CFBundleExecutable = Normie`, `LSMinimumSystemVersion = 13.0`).
  - Renders `AppIcon.icns` from `build/icon.png` without launching Electron.
  - Uses empty entitlements (`<dict/>` in `build/entitlements.mac.plist`), dropping V8's `com.apple.security.cs.allow-jit`.
  - Inside-out Developer ID Application signing (`--options runtime --timestamp`, Team `5U2B7W5F39`), with `Normie Local Signing` / ad-hoc fallback for local dev builds.
  - Notarizes & staples `Normie.app` before creating `Normie-<version>-arm64-mac.zip` (`ditto -ck --keepParent`) and creating/signing/notarizing/stapling `Normie-<version>-arm64.dmg`.
- **Custom Rust self-updater (`v0.2.0+`):**
  - Queries `latest-mac.json` attached to GitHub Releases (`{ version, url, sha256, size, notes }`) while preserving Normie's `UpdateState` UI and `NORMIE_UPDATE_FEED` smoke test harness.
  - Downloads `.zip`, extracts via `ditto -xk`, verifies SHA-256 + SemVer > running + `SecStaticCodeCheckValidityWithErrors` against `identifier "dev.normie.app"` & Team `5U2B7W5F39`, strips `com.apple.quarantine`, swaps `/Applications/Normie.app` atomically via POSIX `flock` + `renamex_np(RENAME_SWAP)`, and relaunches via detached `/usr/bin/open -n /Applications/Normie.app`. Falls back to a browser "Download update" prompt if `/Applications` is not writable.
- **`v0.1.x` → `v0.2.0` `Squirrel.Mac` transition bridge:**
  - Keep `Normie-<version>-arm64-mac.zip` asset naming compatible with `update.electronjs.org` / `Squirrel.Mac`.
  - In release `v0.2.0` only, ship a minimal signed Mach-O trampoline binary at `Normie.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt` handling `argv[1] == "___launch___"` via `/usr/bin/open` so existing `v0.1.x` clients swap and relaunch seamlessly into Rust `v0.2.0`. Remove the trampoline in `v0.2.1+`.

---

## 8. Verification and Benchmark Harness

- **Unit & core integration tests (`cargo test`):** SQLite 38-step migration & query tests, Electron `safeStorage` crypto round-trip tests, HTML/CSS sanitizer tests, `Split`/search rule tests, MIME build/parse tests, and in-process mock IMAP/SMTP server tests.
- **Headless UI & live WebKit smoke tests:** `rune-headless` smoke suite replacing `src/main/smoke.ts` (keyboard navigation, `Unified Inbox`, `Splits`, Command Palette, fake `Account` sign-in retry, Composer/Outbox, `NORMIE_UPDATE_FEED` stub update server) plus the live `WKWebView` security & focus selftest.
- **100k-message release budget check (`normie-bench`):** Runs headless + live interactive frame, startup, and memory checks against `store-100k.sqlite`, enforcing ≤ 16 ms p95 interactive latency, cold start budget, and settled memory ceiling.

---

## 9. Completed Cutover Milestones (`v0.2.0`)

| Milestone                             | Scope                                                                                                                                                                                                                             |
| ------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **M1 — Foundation & Workspace**       | Create root Cargo workspace (`normie-core`, `normie-sync`, `normie-app`), 38-step SQLite schema + WAL reader/writer actors, config/theme loaders, `notify` watcher, and CI verification.            |
| **M2 — Auth, Sync & Scheduler**       | OAuth2 PKCE loopback + `safeStorage` silent Keychain migration, vendored `async-imap` + `mail-send` + `mail-parser`, per-`Account` sync/`IDLE`, and Tokio scheduler (`Snooze`, `Reminder`, `Outbox`).                             |
| **M3 — Inbox Shell & Themes**         | Virtualized `Unified Inbox`, `Splits`, custom `keymap.json` engine, Command Palette, grouped `Theme` + 3-way `Color Mode` + diagonal split preview tiles, bundled Geist/Katagami fonts, macOS menu/tray/notifications/login item. |
| **M4 — Secure HTML Reader**           | Production `WKWebView` Reader + `html5ever`/`cssparser` sanitizer + 32-Thread LRU prefetch cache + Shadow DOM + CSP `i`/`Shift+I` reload + attachment open/save + external link delegates + overlay focus handoff.                |
| **M5 — Composer, Search & Triage**    | Pure Rune `TextEdit` Compose/Reply/Forward, `Identity` selector, Contacts autocomplete, Snippets, attachment picker + drag-and-drop, draft autosave, search, undo-send & `Send Later`.                                            |
| **M6 — Packaging, Updater & Cutover** | Repo-owned macOS bundler/notarizer, custom Rust updater + `v0.2.0` `ShipIt` trampoline, `rune-headless` smoke + live IMAP tests + `normie-bench` 100k suite.                                                                      |

### Cutover Gates (Passed for `v0.2.0`)

1. **Feature parity:** All `v0.1.3` workflows verified green in `cargo test` + `rune-headless` smoke suite.
2. **Performance budgets:** `normie-bench` passes all 100k-message interactive (`< 16 ms` p95), cold-start, and memory budgets.
3. **Real-account dogfooding:** Signed `.app` dogfooded cleanly on live Gmail (`X-GM-THRID`, `X-GM-LABELS`, `CONDSTORE`, OAuth refresh) and iCloud/IMAP `Account`s with signed Keychain ACL validation.
4. **Live `v0.1.x` → `v0.2.0` upgrade:** Verified end-to-end signed Electron `v0.1.x` self-update into signed/notarized Rust `v0.2.0`, confirming auto-relaunch (`ShipIt` trampoline), intact `normie.sqlite`, intact user settings/themes, and silent Keychain credential continuity.
