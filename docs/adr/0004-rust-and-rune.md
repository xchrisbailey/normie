# Rust and Rune as the desktop runtime (v0.2.0)

Normie `v0.2.0` is rebuilt in Rust using `anomalyco/rune` for GPU-rendered UI and macOS shell integration, with an embedded `WKWebView` via `rune::NativeView` strictly for the HTML email Reader, targeting Apple Silicon macOS first while preserving [no server backend](0002-no-backend.md) and [Gmail over IMAP](0003-gmail-over-imap.md). This triggers the revisit clause in the prior Electron ADR after `npm run bench` missed the 16 ms p95 interactive frame budget on four key paths at 100k messages, whereas `spikes/rune/` hit 0.45–1.36 ms CPU frame p95, 110.3 ms cold start, and 96.0 MB settled app footprint with a working isolated `WKWebView` Reader.

## Considered Options

- **Electron (`v0.1.x`, dropped):** Shipped first with Chromium, `imapflow`, `mailparser`, `nodemailer`, and `better-sqlite3`, but failed the 100k-message 16 ms p95 interactive budgets and carries Chromium's high idle memory floor and startup latency.
- **Tauri or Electrobun:** Lighter than Electron, but still splits app chrome into OS webviews or JS runtimes rather than driving lists, virtual scrolling, and keyboard navigation directly in Rust.
- **Native Swift / AppKit (`SwiftUI`):** Fast on macOS, but offers worse Rust ergonomics for the mail core (`async-imap`, `mail-send`, `rusqlite`, `html5ever`) and foregoes Rune's retained/GPU rendering model.

## Consequences

- Active Rust development lives on a dedicated `rust` branch with a root Cargo workspace (`Cargo.toml`, `crates/normie-core`, `crates/normie-sync`, `crates/normie-app`) while `main` keeps Electron `v0.1.x` buildable for maintenance until all cutover gates pass for `v0.2.0`.
- Pure Rune `TextEdit` handles Compose, Reply, Forward, and Command Palette without WebKit; `WKWebView` runs strictly for HTML mail reading with arbitrary page JS disabled and strict CSP/Shadow DOM isolation.
- macOS Apple Silicon ships first (`dev.normie.app`, Team `5U2B7W5F39`) with seamless data-folder, SQLite, Keychain, and `Squirrel.Mac` → `v0.2.0` upgrade continuity.
