## Agent skills

### Issue tracker

Issues are tracked in GitHub Issues for xchrisbailey/normie, through the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Uses the default label names: needs-triage, needs-info, ready-for-agent, ready-for-human, wontfix. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.

### Checks

Every push (`.githooks/pre-push`) and CI (`.github/workflows/verify.yml`, macOS) runs:

- `cargo fmt --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo run -p normie-app -- --smoke`
- `cargo run --release -p normie-bench -- --smoke`

New UI gets coverage in `crates/normie-app/src/smoke.rs` (driven through `rune::HeadlessRuntime`); a bug fix's check fails on the old code first. Run `cargo run -p normie-app -- --webview-selftest` when touching the `WKWebView` Reader, `cargo run --release -p normie-bench` when touching the key path, memory, or startup, and `cargo run -p normie-app -- --fake` for looking at UI by hand.

`cargo test --workspace` includes `tear-pbt` property tests (`normie-core`, `normie-sync`) and `tear-host` model-based tests (`crates/normie-tear`); with the `tear` CLI installed, `tear test crates/normie-tear/Cargo.toml` can also be used for interactive recording/replay (`tear view`, `--replay`, `--plant-bug`).

### Architecture (v0.2.0)

`main` runs the Rust + Rune `v0.2.0` workspace (`Cargo.toml`); legacy Electron `v0.1.x` is archived at tag `v0.1.3`. See `docs/adr/0004-rust-and-rune.md` and `docs/architecture/rust-rune-v0.2.md`.
