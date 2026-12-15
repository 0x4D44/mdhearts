# Coding Standards

_Last updated: 24 September 2025_

- **Rust edition:** Target Rust 1.88+ with the 2024 edition across all crates (`Cargo.toml` already set; required for Edition 2024 `if let ... && ...` let-chains).
- **Workspace layout:**
  - `hearts-core` – deterministic rules and game state, pure Rust, no platform bindings.
  - `hearts-app` – controller, AI planners (`bot/`), CLI tooling, and Windows-specific Win32/Direct2D UI (`platform/`).
  - `hearts-wasm` – `wasm-bindgen` bridge (`HeartsEngine`) backing the static browser UI in `web/`.
- **Tooling:** Run `cargo fmt --all` and `cargo clippy --workspace -- -D warnings` before pushing. CI enforces both plus `cargo test`.
- **Safety:** Keep unsafe blocks isolated in `hearts-app::platform` modules; document invariants and prefer safe abstractions in shared crates.
- **Testing:**
  - Core engine changes require unit tests in `hearts-core`.
  - UI/state view model logic should include integration tests where feasible (e.g., state transitions).
- **Dependencies:** Use workspace-wide versions; review licensing when importing assets or crates. Reuse `mdsol` assets via scripts checked into `tools/` (TBD in later phase).
- **Code review checklist:** API docs updated, public structs/enums documented, error handling uses `Result<T>` with descriptive variants, no `unwrap()` in production paths.
