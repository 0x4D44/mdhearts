# CLAUDE.md

Guidance for Claude Code (and other coding agents) working in this repository.

## Project

**mdhearts** is a Rust implementation of the card game Hearts: a deterministic rules
engine, fair AI players, and one cross-platform UI (Windows, macOS, Linux, Web/WASM).
Read [ARCHITECTURE.md](ARCHITECTURE.md) first. Per-area docs: `docs/ai.md` (bots and
benchmarks), `docs/nn.md` (neural networks), `docs/BUILDING.md` (platforms, packaging, CI),
`crates/hearts-gui/README.md` (UI).

## Commands

```bash
cargo build --workspace                 # build everything (toolchain pinned in rust-toolchain.toml)
cargo test --workspace                  # all tests
cargo fmt --all                         # format (must be clean)
cargo clippy --workspace --all-targets -- -D warnings   # lint (must be clean)
```

## Rules for changes

1. **Determinism:** the engine and bots are deterministic given seeds. Use `hearts_core::Rng64`,
   never OS randomness or wall-clock time in game or AI logic.
2. **Fairness:** bots only receive `PlayerView`. Never add an API that exposes other hands to a bot.
3. **No environment variables** for configuration. Use typed config structs with serde defaults
   and CLI flags or settings files.
4. **No `unsafe`** (workspace lint `unsafe_code = "forbid"`).
5. **WASM-safe:** core, ai, nn and game must compile for `wasm32-unknown-unknown`
   (no threads, files, or `Instant` in those crates).
6. **Small files:** keep modules focused (target < 600 lines).
7. **Tests:** rules changes need unit tests; AI changes need a benchmark result
   (`mdhearts-cli bench`) in the PR description.
