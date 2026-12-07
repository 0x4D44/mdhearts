# MDHearts

A modern implementation of the classic card game **Hearts**, written in Rust. It runs
natively on **Windows, macOS and Linux** and in the **browser** (WebAssembly), from one
codebase. The AI opponents play fairly: they never see your cards.

## Features

* **Play:** a felt table with animated dealing, passing, card play and trick collection,
  synthesized sound effects, keyboard controls, and a moon-shot celebration.
* **Help while you play:** undo to your previous decision, hints with a reason ("duck under
  the A♠…"), legal-move highlighting, a trick history and last-trick viewer, and a running
  score sheet with moon markers.
* **Your progress:** the game in progress is saved and restored automatically, plus
  lifetime statistics overall and per difficulty, and settings for difficulty, rule
  variants, animation speed, sound and ten card backs.
* **Rules:** classic Microsoft Hearts by default. Options include the target score, moon
  scoring (add 26 to the others or subtract 26 from yourself), the queen of spades breaking
  hearts, the jack of diamonds worth −10, points on the first trick, and no-pass games.
* **Four AI levels:**

| Level | Approach |
|---|---|
| Easy | A few simple rules; makes beginner mistakes on purpose |
| Normal | Card-counting heuristic with void inference, moon attempts and blocking |
| Hard | Determinized Monte Carlo search (sampling hidden hands consistent with what has been seen) plus an exact endgame |
| Expert | Hard with opponent modelling, search-based passing and a bigger budget |

Measured strength is in [docs/ai.md](docs/ai.md). The neural-network experiments are in
[docs/nn.md](docs/nn.md).

## Quick start

```bash
cargo run -p hearts-gui --release       # desktop app (binary: mdhearts)
```

For the web version:

```bash
cargo install trunk --locked
cd crates/hearts-gui && trunk serve --release   # http://127.0.0.1:8080
```

Linux needs the usual windowing and audio headers, and Windows and macOS need nothing
extra. Full per-platform instructions and packaging (Windows installer, macOS `.app`/`.dmg`,
Linux tarball, web zip) are in [docs/BUILDING.md](docs/BUILDING.md).

## Tools

```bash
cargo run -p hearts-cli --release -- bench --test hard --baseline normal --deals 200 --threads 2
cargo run -p hearts-cli --release -- explain --help
cargo run -p hearts-cli --release -- replay saved-game.json
```

`bench` is a duplicate-format benchmark. Each deal is played four times with the test bot
rotated through every seat, as full games, and the report includes confidence intervals.

## Project layout

| Crate | Purpose |
|---|---|
| `hearts-core` | Deterministic rules engine, player views (information sets), replayable game records |
| `hearts-ai` | Bots (Easy, Normal, Hard, Expert), sampling and search, benchmark arena |
| `hearts-nn` | Neural-network features and pure-Rust inference |
| `hearts-game` | Session layer: undo, hints, history, stats, settings, save/restore |
| `hearts-gui` | The eframe app for desktop and web |
| `hearts-cli` | `mdhearts-cli`: bench, explain, replay |
| `hearts-train` | Self-play data generation and network training (not shipped) |

See [ARCHITECTURE.md](ARCHITECTURE.md) for the design. [docs/v1-assessment.md](docs/v1-assessment.md)
records why v1 was rewritten.

## Development

```bash
cargo test --workspace
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
```

The toolchain is pinned in `rust-toolchain.toml` (Rust 1.100.1). CI builds and tests on
Linux, macOS and Windows and builds the web version (`.github/workflows/`).

## Licence

Card art is CC0 (see `assets/card_back_license.txt`). The code has no licence file yet.
