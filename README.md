# Normie

A keyboard-first desktop mail client for macOS. Normie puts Gmail, iCloud and any IMAP/SMTP server into one fast inbox that you drive almost entirely from the keyboard.

There's no Normie server: the app talks straight to your mail servers and keeps its copy of your mail in a local SQLite database on your Mac.

## Features

- **One Unified Inbox** for every Account, split into tabs (Inbox, Important, Other, Newsletters, VIP, and one per Account), with your own Splits on top.
- **Triage from the keyboard**: Done, Delete, Star, Mute, Label, Snooze ("tomorrow 9", "fri 2pm") and Undo, each one key. `Cmd-K` lists every action; `?` shows every key.
- **Writing**: reply, reply all, forward, Undo Send, Send Later, Reminders (the Thread comes back if nobody writes back), snippets, attachments by drag and drop, drafts, and several From addresses (Identities) per Account.
- **Search** across your mail with `from:`, `to:`, `subject:` and quoted phrases.
- **Privacy**: remote images stay hidden until you ask for them, per Thread or per sender.
- **Looks**: 14 bundled themes (Normie, Catppuccin, Dracula, GitHub, Nord, Solarized, Tokyo Night), or any VS Code color theme you drop in. Two typefaces, Geist and Katagami, with a choice of faces, text size, row height and column width.
- **Lives in the menu bar** when its window is closed, with an unread or Inbox count, notifications, and start at login.
- **Your own keys, snippets and Splits** in plain JSON files that apply without a restart.

## Requirements

- A Mac with Apple silicon (the packaged build is arm64 only).
- [Node.js](https://nodejs.org) 26 and npm 12 (`npm install -g npm@12`). npm 12 is needed for the `allowScripts` field in `package.json`, which approves better-sqlite3's install script.
- Xcode Command Line Tools (`xcode-select --install`), for `codesign` and git.
- For Gmail: a Google Cloud OAuth client of your own (see [Adding Accounts](#adding-accounts)). iCloud and other IMAP servers need nothing extra.

## Quick start

```sh
git clone https://github.com/xchrisbailey/normie.git
cd normie
npm install
npm run start:fake
```

`npm run start:fake` builds the app and opens it on a fake mailbox, so you can try every key without signing in to anything. Its data lives in `.normie-fake/` in the repo.

`npm start` runs the same build against your real Accounts. For a permanent install, use the steps below.

## Installing Normie as an app

**From a release:** download `Normie-<version>-arm64.dmg` from [Releases](https://github.com/xchrisbailey/normie/releases), open it and drag Normie to Applications. Release builds are signed with a Developer ID and notarized by Apple, so macOS opens them without a warning.

A release build updates itself. It checks GitHub Releases shortly after launch and every few hours after that, and downloads a new version in the background. When the download finishes, **Update** shows in the header: click it, or choose Restart to Update from the palette or the Normie menu. Normie never restarts on its own. Check for Updates (palette, or Normie menu) checks right away. Updates only work from the Applications folder, so if Normie is running from somewhere else, Check for Updates offers to move it there. Builds from source (`npm run install-app`, `npm start`) and v0.1.0 don't update themselves. Download a later release from Releases once to switch over.

**From source:**

1. **Signing, once per Mac.** Normie keeps your Account passwords and tokens in the Keychain under "normie Safe Storage". Whether macOS asks for them after an update depends on what the build is signed with; `npm run package` picks the best certificate in your keychain and says which:
   - **A "Developer ID Application" certificate** (from an Apple Developer account, in your login keychain): answer "Always Allow" once and it holds for every later build. macOS remembers the app by its Team ID.
   - **No Apple account:** `npm run signing-cert` makes a self-signed "Normie Local Signing" certificate (macOS asks for your password once, to trust it). A self-signed certificate has no Team ID, so macOS remembers each build by its exact contents and asks once after every update. Without any certificate, builds are signed ad-hoc and behave the same way.

2. **Build and install:** `npm run install-app`. It builds Normie.app, replaces the copy in `/Applications` (or a folder you pass: `npm run install-app -- ~/Applications`), and checks the signature. It refuses while Normie is running, so quit it first.

   If you'd rather have a disk image, `npm run package` makes a DMG and a zip in `dist/`; open `dist/Normie-<version>-arm64.dmg` and drag Normie to Applications.

3. **Open it** from Applications. A build signed with Normie Local Signing or ad-hoc isn't notarized, so if macOS says it can't check the developer (for example, after copying the app from another Mac), right-click it and choose Open once.

Normie starts at login and stays in the menu bar when you close its window. Quit (`Cmd-Q`, or Quit Normie in the menu bar envelope) really quits. Start at login can be turned off in Settings → General.

**To update**, pull the latest code, quit Normie and run `npm run install-app` again. The menu bar menu and About Normie show which build you're running: its commit and when it was built.

Your mail, Accounts and settings stay in `~/Library/Application Support/normie/` across updates. The development build (`npm start`) and the installed app share that folder, so run one at a time. They can each keep their passwords under their own Keychain key, so the first time the installed app runs an Account may show "Sign in again"; signing in once fixes it.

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

Settings (`Cmd-,`) has four tabs. Every change applies at once and is kept in `settings.json` in the data folder.

| Tab            | What's there                                                                                                                                                               |
| -------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Accounts**   | Add, remove and sign in to Accounts again; edit each Account's Identities (the From addresses it sends as)                                                                 |
| **Appearance** | Typeface (Geist or Katagami), Font (Sans, Serif and Mono; Katagami adds Round and Text), text size, row height, column width, reduce motion, and the theme                 |
| **Mail**       | When Threads are marked read, remote images (ask, from people you know, always), where to go after Done or Snooze, the Undo Send window, and the default From for new mail |
| **General**    | Start at login, notifications (off, Important, all new mail), the menu bar count (Inbox, unread, none), and 12- or 24-hour time                                            |

### Typefaces

Normie bundles two typeface families. **Geist** is the default, in Sans, Serif and Mono. **Katagami** (by Kevin Liu, under the SIL Open Font License, in `src/renderer/fonts/katagami/`) adds five faces: Sans, Round, Text, Serif and Mono. With Katagami chosen, the app's small mono labels use Katagami Mono too. Katagami's Sans, Round, Text and Serif carry Latin, Greek and Cyrillic; other scripts fall back to the system's fonts.

### Themes

By default Normie follows the system's light and dark with Normie Light and Normie Dark. In Settings → Appearance you can turn that off and pick one theme, or keep following the system and choose which theme stands in for light and which for dark. `Cmd-K` → "Theme: Follow the System" goes back to following it.

Any VS Code color theme works: put its `.json` in a `themes/` folder in the data folder and it shows up without a restart. A file with a bundled theme's name replaces that theme. Normie uses only a theme's `colors`.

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

Each entry replaces an action's keys; `[]` unbinds it. Action ids are in `src/renderer/commands/registry.ts`. Problems (unknown actions, malformed keys, clashes) show as a note in the top bar.

```json
{ "thread.done": ["e", "y"], "thread.star": "Shift-S", "thread.mute": [] }
```

### Snippets: `snippets.json`

Type `;` and a trigger in a message, then Tab, to expand it; or pick one by name from `Cmd-K` while writing.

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

The spec is [#3](https://github.com/xchrisbailey/normie/issues/3); the vocabulary (Account, Thread, Split, Done…) is in [`GLOSSARY.md`](GLOSSARY.md) and decisions are in [`docs/adr/`](docs/adr/).

`npm run dev:fake` runs with hot reload against the fake mailbox: window edits apply in place, and main, data and sync edits restart the app. `npm run dev` does the same with your real Accounts.

`npm install` points git at `.githooks/`, whose pre-push hook runs `npm run verify`. CI runs the same check on macOS for every pull request and for `main` (`.github/workflows/verify.yml`).

### Commands

| Command                                   | What it does                                                                                                                                                                           |
| ----------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `npm run build`                           | Build every process into `out/` with electron-vite (`electron.vite.config.mts`)                                                                                                        |
| `npm run dev` / `npm run dev:fake`        | Run with hot reload. `dev:fake` uses the fake mailbox and its own data folder                                                                                                          |
| `npm start`                               | Build and run the app                                                                                                                                                                  |
| `npm run start:fake`                      | Build and run against a fake mailbox, no Account needed                                                                                                                                |
| `npm run verify`                          | Typecheck, lint, format check, tests, process-boundary check and smoke: what the pre-push hook and CI run                                                                              |
| `npm run lint`                            | oxlint with `@cloudflare/oxlint-config` (`oxlint.config.mts`), type-aware; warnings fail too                                                                                           |
| `npm run format`                          | oxfmt (`.oxfmtrc.json`); verify runs `npm run format:check`                                                                                                                            |
| `npm test`                                | Core tests over the fake provider                                                                                                                                                      |
| `npm run typecheck`                       | TypeScript                                                                                                                                                                             |
| `npm run smoke`                           | Launch the app hidden with the fake provider and drive it through its main screens                                                                                                     |
| `npm run package`                         | The Mac app, a DMG and a zip in `dist/` (`npm run package:dir` for just the app)                                                                                                       |
| `npm run signing-cert`                    | Once per Mac without a Developer ID certificate: a self-signed one to sign builds with (see [Installing](#installing-normie-as-an-app))                                                |
| `npm run install-app`                     | Build the app and replace the copy in `/Applications` (refuses while Normie is running)                                                                                                |
| `npm run smoke:packaged`                  | The smoke check against the packaged app                                                                                                                                               |
| `npm run real-copy -- <probe.ts>`         | Run a probe (see `scripts/probes/`) against a read-only copy of your real store                                                                                                        |
| `npm run bench`                           | The performance budgets against a 100,000-message fixture                                                                                                                              |
| `GMAIL_USER=you@domain npm run test:live` | Read-only checks against real Gmail (browser sign-in). Add `GMAIL_LIVE_WRITE=1` to also mark one message Done and put it back, and `GMAIL_LIVE_SEND=1` to send one message to yourself |

### Releasing

1. Bump `version` in `package.json` (and `package-lock.json`: `npm version <x.y.z> --no-git-tag-version` does both) and merge that to `main`.
2. Tag the merge commit and push the tag: `git tag v<x.y.z> && git push origin v<x.y.z>`.

The `release` workflow then builds the app, signs it with the Developer ID certificate, has Apple notarize the app and the DMG, smokes the signed build, and attaches the DMG and zip to a GitHub Release. It fails when the tag doesn't match `package.json`. Pull requests that change the signing (the workflow, `build/entitlements.mac.plist`, `scripts/package.mjs`) run the same steps without the Release.

It needs these repository secrets:

| Secret                                 | What                                                                                               |
| -------------------------------------- | -------------------------------------------------------------------------------------------------- |
| `CSC_LINK`, `CSC_KEY_PASSWORD`         | The Developer ID Application certificate and its key as a `.p12`, base64-encoded, and its password |
| `APPLE_API_KEY_P8`                     | An App Store Connect API key (Developer role): the `.p8` file's contents                           |
| `APPLE_API_KEY_ID`, `APPLE_API_ISSUER` | That key's Key ID and Issuer ID                                                                    |

### Layout

```
src/
├── core/      # the core: store, data service, sync engine, provider interface, fake provider, rpc
├── main/      # Electron main: windows, menu bar, accounts and sign-in, themes, smoke and drive
├── data/      # data utility process: owns SQLite
├── sync/      # sync utility process: talks to mail servers
├── preload/   # forwards the core's MessagePort into the page
└── renderer/  # React UI; reaches the core only through its MessagePort
```

New UI gets a step in `src/main/smoke.ts` that reaches it the way a person would, through `src/main/drive.ts`.
