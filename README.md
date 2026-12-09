# Normie

A keyboard-first desktop mail client for macOS, built in Rust with [Rune](https://github.com/anomalyco/rune). Normie puts Gmail, iCloud and any IMAP/SMTP server into one fast inbox that you drive almost entirely from the keyboard.

There's no Normie server: the app talks straight to your mail servers and keeps its copy of your mail in a local SQLite database on your Mac.

## Features

- **One Unified Inbox** for every Account, split into tabs (Inbox, Important, Other, Newsletters, VIP, and one per Account), with your own Splits on top.
- **Triage from the keyboard**: Done, Delete, Star, Mute, Label, Snooze ("tomorrow 9", "fri 2pm") and Undo, each one key. `Cmd-K` lists every action; `?` shows every key.
- **Writing**: reply, reply all, forward, Undo Send, Send Later, Reminders (the Thread comes back if nobody writes back), snippets, attachments by drag and drop, drafts, and several From addresses (Identities) per Account.
- **Search** across your mail with `from:`, `to:`, `subject:` and quoted phrases.
- **Privacy**: remote images stay hidden until you ask for them, per Thread or per sender.
- **Looks**: 20 bundled Themes (including Normie Light/Dark, Catppuccin, Dracula, GitHub, Gruvbox, Kanagawa, Nord, Rose Pine, Solarized, Tokyo Night), or any VS Code color theme you drop in. Two typefaces, Geist and Katagami, with a choice of faces, text size, row height, column width, and Color Mode (Light, Dark, System).
- **Lives in the menu bar** when its window is closed, with an unread or Inbox count, notifications, and start at login.
- **Your own keys, snippets and Splits** in plain JSON files that apply without a restart.

## Requirements

- A Mac with Apple silicon (the packaged build is arm64).
- A [Rust toolchain](https://rustup.rs/) (stable, with `clippy`).
- Xcode Command Line Tools (`xcode-select --install`), for Apple SDKs, `codesign` and git.
- For Gmail: a Google Cloud OAuth client of your own (see [Adding Accounts](#adding-accounts)). iCloud and other IMAP servers need nothing extra.

## Quick start

```sh
git clone https://github.com/xchrisbailey/normie.git
cd normie
cargo run -p normie-app -- --fake
```

`cargo run -p normie-app -- --fake` opens Normie on a seeded fake mailbox (`normie-fake.sqlite` in the data folder, or set `NORMIE_USER_DATA` / `NORMIE_DB` to isolate it), so you can try every key without signing in to anything.

`cargo run -p normie-app` runs the app against your real Accounts. For a permanent install, use the steps below.

## Installing Normie as an app

**From a release:** download `Normie-<version>-arm64.dmg` from [Releases](https://github.com/xchrisbailey/normie/releases), open it and drag Normie to Applications. Release builds are signed with a Developer ID and notarized by Apple, so macOS opens them without a warning.

A release build updates itself from GitHub Releases (`latest-mac.json`). It checks shortly after launch and periodically after that, and downloads a new version in the background. When the download finishes, **Update** shows in the header: click it, or choose Restart to Update from the palette or the Normie menu. Normie never restarts on its own. Check for Updates (palette, or Normie menu) checks right away. Updates only work from the Applications folder, so if Normie is running from somewhere else, Check for Updates offers to move it there.

**From source:**

1. **Signing, once per Mac.** Normie keeps your Account passwords and tokens in the macOS Keychain. Builds signed with a **Developer ID Application** certificate preserve Keychain access across updates cleanly; ad-hoc or self-signed builds are tied to the binary signature and may ask once after a rebuild.

2. **Build and package:**
   ```sh
   cargo build --release -p normie-app -p normie-bundle
   target/release/normie-bundle package \
     --version 0.2.0 \
     --binary target/release/normie-app \
     --shipit-bin target/release/shipit \
     --out-dir dist
   ```
   (Use `normie-bundle app` if you only want `dist/Normie.app` without a `.zip` and `.dmg`, and pass `--identity <NAME>` if you want a specific certificate in your keychain.) Copy `dist/Normie.app` into `/Applications`.

3. **Open it** from Applications. A build that is not signed with Developer ID and notarized will need right-click → Open once if downloaded or quarantined.

Normie starts at login by default and stays in the menu bar when you close its window. Quit (`Cmd-Q`, or Quit Normie in the menu bar envelope) really quits. Start at login can be turned off in Settings → General.

Your mail, Accounts and settings stay in `~/Library/Application Support/normie/` across updates (`normie.sqlite`, `settings.json`, `splits.json`, `snippets.json`, `keymap.json`, `themes/`). Upgrading from Electron `v0.1.x` automatically migrates existing `normie.sqlite`, settings, and macOS Keychain credentials (`normie Safe Storage`).

## Adding Accounts

Open Settings (`Cmd-,`) → Accounts → Add an Account. A first launch with no Accounts offers the same buttons.

### iCloud

Use your `@icloud.com` address and an **app-specific password**, not your Apple Account password. Make one at [account.apple.com](https://account.apple.com) → Sign-In and Security → App-Specific Passwords.

### Other IMAP servers

Enter your address, password (or app password), and your IMAP and SMTP servers. The username defaults to your email address.

### Gmail

Gmail signs in through Google in your browser, so Normie needs an OAuth client. Normie doesn't ship one: you make your own in Google Cloud, once.

1. In the [Google Cloud console](https://console.cloud.google.com/), create a project (or pick one).
2. Set up the OAuth consent screen (Google Auth Platform → Branding / Audience). An "External" app in testing is fine; add your Gmail address as a test user.
3. Under Clients, create an OAuth client of type **Desktop app**, and download its JSON.
4. Save that file as `~/.config/normie/google-oauth-client.json` (or point `NORMIE_GOOGLE_CLIENT` at it).

Then choose Gmail… in Settings → Accounts, and sign in in the browser window that opens. Normie asks for full mail access (`https://mail.google.com/`) and talks to Gmail over IMAP. Keep the client file out of the repo.

## Settings

Settings (`Cmd-,`) has five tabs. Changes save to `~/Library/Application Support/normie/` and apply immediately.

| Tab            | What's there                                                                                                                                                               |
| -------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Accounts**   | Add, remove and sign in to Accounts again; edit each Account's Identities (the From addresses it sends as)                                                                 |
| **Splits**     | Reorder, edit, create, or delete Inbox Splits (`splits.json`)                                                                                                              |
| **Appearance** | Typeface (Geist or Katagami), Font (Sans, Serif and Mono; Katagami adds Round and Text), text size, row height, column width, Color Mode, reduce motion, and the Theme     |
| **Mail**       | When Threads are marked read, remote images (ask, from people you know, always), where to go after Done or Snooze, the Undo Send window, default From, and Snippets        |
| **General**    | Start at login, notifications (off, Important, all new mail), the menu bar count (Inbox, unread, none), 12- or 24-hour time, and updates                                   |

### Typefaces

Normie bundles two typeface families. **Geist** is the default, in Sans, Serif and Mono. **Katagami** (by Kevin Liu, under the SIL Open Font License, in `assets/fonts/katagami/`) adds five faces: Sans, Round, Text, Serif and Mono. With Katagami chosen, the app's small mono labels use Katagami Mono too. Katagami's Sans, Round, Text and Serif carry Latin, Greek and Cyrillic; other scripts fall back to the system's fonts.

### Themes

By default Normie follows the system's light and dark with Normie Light and Normie Dark. In Settings → Appearance you can pick Light, Dark, or System Color Mode, and choose any light/dark Theme pair. `Cmd-K` → "Theme: Follow the System" goes back to following the system.

Any VS Code color theme works: put its `.json` in a `themes/` folder in the data folder and it shows up without a restart. A file with a bundled Theme's name replaces that Theme. Normie uses only a theme's `colors`.

## Keys

`?` shows every key on one sheet; `Cmd-K` opens the palette, which lists every action with its key.

|                           |                                                                                              |
| ------------------------- | -------------------------------------------------------------------------------------------- |
| `j` / `k`, `Enter`, `Esc` | Move, open a Thread, back to the list                                                        |
| `e`                       | Done                                                                                         |
| `#`                       | Delete (to Trash; `z` can bring it back for 10 s)                                            |
| `s`                       | Star or unstar                                                                               |
| `u`                       | Mark read or unread                                                                          |
| `m`                       | Mute: Done now and whenever new mail arrives in it                                           |
| `l`                       | Apply a Label                                                                                |
| `h`                       | Snooze: type a time in plain words ("tomorrow 9", "fri 2pm", "in 3 hours")                   |
| `Shift-U`                 | Unsnooze (from the Snoozed tab)                                                              |
| `z`                       | Undo the last action                                                                         |
| `g i`, `g g`, `Shift-G`   | Inbox, first Thread, last Thread                                                             |
| `Tab` / `Shift-Tab`       | Next or previous Split; `1`–`9` open an Account's tab and `0` the whole Inbox                |
| `Space` / `Shift-Space`   | Scroll the open Thread                                                                       |
| `i` / `Shift-I`           | Load hidden images in this Thread / always from these senders                                |
| `/`                       | Search: words, "a phrase", `from:`, `to:`, `subject:`; Enter goes to the results, Esc closes |
| `c`, `r`, `Shift-R`, `f`  | Compose, reply, reply all, forward                                                           |
| `Cmd-Z`                   | Undo Send (for 5 s after sending, or the window set in Settings → Mail)                      |
| `Cmd-Shift-N`             | Check every Account for new mail now                                                         |
| `Cmd-,`                   | Settings                                                                                     |

In the composer: `Cmd-Enter` sends, `Cmd-Shift-Enter` sends later (at a time in plain words; scheduled messages are in `Cmd-K`), `Cmd-Shift-H` sets a Reminder (the Thread comes back if nobody but you writes by then), `Esc` closes and keeps a draft, `Cmd-Shift-Backspace` discards it, `Cmd-Shift-A` attaches files (or drop them on it), and `Cmd-K` inserts a snippet. Drafts reopen from `Cmd-K`.

## Making it yours

These files live in the data folder, `~/Library/Application Support/normie/`. Each applies without a restart, and a mistake in one shows as a note in the top bar while the rest of the file still applies.

### Your own keys: `keymap.json`

Each entry replaces an action's keys; `[]` unbinds it. Action ids are in [`crates/normie-core/src/keymap.rs`](crates/normie-core/src/keymap.rs). Problems (unknown actions, malformed keys, clashes) show as a note in the top bar.

```json
{ "thread.done": ["e", "y"], "thread.star": "Shift-S", "thread.mute": [] }
```

### Snippets: `snippets.json`

Type `;` and a trigger in a message, then Tab, to expand it; or pick one by name from `Cmd-K` while writing. You can also manage snippets in Settings → Mail.

```json
{ "thanks": "Thanks so much!", "sig": { "name": "Signature", "text": "Chris\nSent from Normie" } }
```

### Splits: `splits.json`

The Inbox has tabs: Inbox (everything), Important (VIPs and people you've written to), Other, Newsletters, VIP, and one per Account when you have several. "Add Sender to VIP" is in `Cmd-K`.

`splits.json` reorders, renames or hides tabs, adds your own, and chooses which ones notify. Listed tabs show in that order; built-ins you leave out are hidden; `"accounts"` places the per-Account tabs. Your own tabs match on every rule given: `from` (an address or `@domain`, or a list), `account`, `label`, `newsletter`, `vip`.

```json
[
  { "id": "important", "notify": true },
  { "id": "work", "name": "Work", "from": ["@acme.com"], "newsletter": false, "notify": true },
  { "id": "other" },
  { "id": "newsletters", "name": "Reading" },
  { "id": "accounts" }
]
```

### Themes: `themes/`

VS Code color theme files; see [Themes](#themes).

## Development

The vocabulary (Account, Thread, Split, Done…) is in [`GLOSSARY.md`](GLOSSARY.md) and decisions are in [`docs/adr/`](docs/adr/).

Enable `.githooks/` (`git config core.hooksPath .githooks`) so the pre-push hook checks every push before it leaves your Mac. CI runs the same verification suite on macOS for every pull request and push to `main` (`.github/workflows/verify.yml`).

### Commands

| Command                                                     | What it does                                                                              |
| ----------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| `cargo run -p normie-app`                                   | Build and launch Normie against your real Accounts                                        |
| `cargo run -p normie-app -- --fake`                         | Build and launch against a seeded fake mailbox, no Account needed                         |
| `cargo clippy --workspace --all-targets -- -D warnings`     | Lint the workspace (warnings fail)                                                        |
| `cargo test --workspace`                                    | Run unit and integration tests across every crate                                         |
| `cargo run -p normie-app -- --smoke`                        | Drive the UI headlessly through its main workflows against a fake mailbox                 |
| `cargo run -p normie-app -- --webview-selftest`             | Verify the embedded `WKWebView` Reader CSP, Shadow DOM, and focus handoff                 |
| `cargo run --release -p normie-bench -- --smoke`            | Quick release-mode benchmark check against a synthetic fixture                            |
| `cargo run --release -p normie-bench`                       | Run full performance budgets against `bench/.fixtures/store-100k.sqlite`                  |
| `cargo build --release -p normie-app -p normie-bundle`      | Build release binaries (`normie-app`, `normie-bundle`, `shipit`)                          |

### Releasing

1. Bump the workspace `version` in `Cargo.toml` and merge that to `main`.
2. Tag the merge commit and push the tag: `git tag v<x.y.z> && git push origin v<x.y.z>`.

The `release` workflow builds `Normie.app`, signs it with the Developer ID certificate, has Apple notarize the app and the DMG, runs `Normie --smoke` on the signed bundle, generates `latest-mac.json`, and attaches the DMG, zip, and manifest to a GitHub Release. It fails when the tag doesn't match `Cargo.toml`. Pull requests touching `.github/workflows/release.yml`, `build/entitlements.mac.plist`, `build/icon.png`, `crates/normie-bundle/**`, or `Cargo.toml` run the same packaging, signing, and notarization checks without creating a Release.

It needs these repository secrets:

| Secret                                 | What                                                                                               |
| -------------------------------------- | -------------------------------------------------------------------------------------------------- |
| `CSC_LINK`, `CSC_KEY_PASSWORD`         | The Developer ID Application certificate and its key as a `.p12`, base64-encoded, and its password |
| `APPLE_API_KEY_P8`                     | An App Store Connect API key (Developer role): the `.p8` file's contents                           |
| `APPLE_API_KEY_ID`, `APPLE_API_ISSUER` | That key's Key ID and Issuer ID                                                                    |

### Layout

```
crates/
├── normie-core/    # SQLite WAL store, domains, config, themes, keymap, HTML sanitizer
├── normie-sync/    # IMAP/SMTP client, Gmail OAuth2 PKCE, Account manager, sync & scheduler
├── normie-app/     # Rune GPU UI, WKWebView Reader, macOS tray/menu/notifications, updater, smoke
├── normie-bundle/  # Repo-owned macOS bundler, icon generator, signer, notarizer & shipit trampoline
└── normie-bench/   # 100k-message performance benchmark and budget harness
vendor/
└── async-imap/     # Vendored IMAP client with Normie patches
assets/             # Bundled Geist/Katagami fonts, VS Code themes, menu bar tray icons
build/              # App icon (icon.png) and macOS entitlements (entitlements.mac.plist)
```

New UI gets coverage in `crates/normie-app/src/smoke.rs` through `rune::HeadlessRuntime`.
