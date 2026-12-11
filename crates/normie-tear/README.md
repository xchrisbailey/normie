# normie-tear

`tear-host` model-based test binary and `tear-run` integration suite for Normie, plus notes for `tear-pbt` tests in `normie-core` and `normie-sync`.

## Models

| Test ID | Target | Planted Bug (`--plant-bug`) |
| --- | --- | --- |
| `triage-sync` | Optimistic local triage, undo, delete hold, snooze, IMAP faults/sync | `skip-undo-cancel` |
| `outbox-scheduler` | Outbox undo-send, Send Later, 4xx/5xx retries, crash recovery, Reminders | `double-send` |
| `draft-sync` | Local draft autosave, edits, deletions, `[Gmail]/Drafts` sync | `orphan-server-draft` |

## Commands

Run inside Cargo (no external `tear` CLI required):

```sh
cargo test -p normie-tear
```

With the `tear` CLI installed (`cargo install --locked --git https://github.com/anomalyco/tear tear-cli`):

```sh
tear test crates/normie-tear/Cargo.toml --test triage-sync --runs 200
tear test crates/normie-tear/Cargo.toml --test triage-sync --plant-bug
tear test crates/normie-tear/Cargo.toml --test triage-sync --replay <tpbt1_token>
tear test crates/normie-tear/Cargo.toml --test triage-sync --record rec && tear view rec
```

## Gotchas

- **Rust 2024 `gen` keyword:** `tear_pbt::gen` must be imported via raw identifier: `use tear_pbt::r#gen as pbt_gen;`, and tuple generators need `pbt_gen::tuple((a, b))` before `.map(...)`.
- **SQLite FTS5 table name:** The full-text virtual table is named `search` (not `messages_fts`).
- **`SyncEngine` wall-clock coupling:** `SyncEngineConfig::new` defaults `window_days = 90` against wall-clock `current_epoch_ms()`. Deterministic past timestamps get filtered unless `window_days` is raised (e.g., `36_500`). Also guard `SyncEngine::sync_once()` when `pending_status().waiting > 0`, because `sync_once()` calls `self.replay()` using wall-clock `current_epoch_ms()`.
- **`tear-run` on macOS:** Use `HostCommand::new(...).ring2_only()` in integration tests to avoid Ring-1 `DYLD_INSERT_LIBRARIES` preload friction under SIP/Tokio sockets.
- **`.tear-failures/` logs:** `tear-pbt` saves failing cases to `.tear-failures/*.jsonl` (gitignored) and replays them first on the next `cargo test`. Delete stale `.tear-failures/` files if you rename or remove failing tests.
