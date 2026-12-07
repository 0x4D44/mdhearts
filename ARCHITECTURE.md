# MDHearts Architecture (v2)

This is the v2 architecture. It answers one question: *if we built MDHearts from scratch
today, how would we structure it?* It replaced v1 (Win32-only UI, 134 `MDH_*` environment
variables, bots that read hidden hands). `docs/v1-assessment.md` explains why, and v1
remains in git history (tag the commit before 2.0.0 if you need it).

## Principles

1. **Fair by construction.** Bots receive a `PlayerView` (one seat's information set). It
   has no accessor for other hands, so peeking is impossible rather than merely forbidden.
2. **Deterministic and replayable.** The engine owns a portable RNG (`Rng64`). A game is
   `rules + seed + action log` (`GameRecord`). Save/restore, undo, replays, bug reports and
   regression tests are all replays.
3. **No environment variables.** Configuration is typed structs with defaults
   (`Rules`, AI config, UI settings), serialized with serde, and set through UI settings or
   CLI flags. Tuning experiments load a config file explicitly.
4. **One UI for every platform.** A single `eframe`/`egui` front end runs natively on
   Windows, macOS and Linux and in the browser via WebAssembly. No `unsafe`, no platform
   code beyond what eframe provides.
5. **Work budgets, not wall clocks.** AI effort is measured in iterations or samples, which
   keeps decisions reproducible and avoids `std::time::Instant`, which panics on wasm32.
6. **Small modules.** Target < 600 lines per file; split by responsibility.
7. **Measured strength.** AI changes are judged by a duplicate-format benchmark (same deals,
   rotated seats, full games) with confidence intervals, not by "golden" move snapshots.

## Crates

```
crates/
  hearts-core   rules engine. No I/O, no platform deps, no unsafe.
  hearts-ai     bots: Bot trait, difficulty levels, heuristics, determinized search.
  hearts-nn     neural-network feature encoding + pure-Rust inference (wasm-safe).
  hearts-game   session layer for UIs: seats, undo, hints, history, stats, save/load.
  hearts-gui    eframe app (binary `mdhearts`), native + wasm (trunk).
  hearts-cli    tools (binary `mdhearts-cli`): benchmark, self-play, explain, data gen.
training/       Python (PyTorch) scripts that train networks from self-play data.
assets/         card atlas, card backs (CC0).
```

Dependency graph (arrows point at dependencies):

```
hearts-gui ──► hearts-game ──► hearts-ai ──► hearts-nn ──► hearts-core
hearts-cli ──► hearts-game, hearts-ai, hearts-nn, hearts-core
```

### hearts-core
* `Card`, `Rank`, `Suit`, `CardSet` (u64 bitmask), `Seat`, `PassDirection`, `Trick`.
* `Rules`: target score, moon variant, queen breaks hearts, jack of diamonds, points on the
  first trick, passing on or off. Defaults are classic Windows Hearts.
* `Round`: passing then 13 tricks. Every mutation validates fully first (atomic).
* `Game`: rounds to the target, ties share the win, `RoundResult` history with tricks.
  `apply(Action) -> Vec<Event>`; `record()`, `from_record()`, `replay_prefix(n)` for undo.
* `PlayerView`: hand, legal plays, public history, passed and received cards, known voids,
  unseen cards, and `world_with_hands()` to build a determinized `Round` for search.

### hearts-ai
* `trait Bot { name, choose_pass(&PlayerView), decide_play(&PlayerView) -> Decision }`.
* `Difficulty::{Easy, Medium, Hard}` and `make_bot(difficulty, seed)`.
* Typed `AiConfig` (serde, defaults) replaces every `MDH_*` variable.
* Easy: simple sensible rules. Medium: the `hearts-nn` network's move, no search. Hard:
  determinized Monte Carlo search (PIMC) using belief sampling consistent with voids and
  passes, with the card-counting heuristic as its rollout policy (that heuristic is
  also kept as the "Normal" benchmark bot). Using the network inside search, as a prior,
  is available but off, because it did not beat Hard in benchmarks (see `docs/nn.md`).

### hearts-nn
* Fixed feature encoding of a `PlayerView`.
* Small MLP inference in plain Rust (no BLAS, compiles to wasm). Weights are embedded or
  loaded from a compact file exported by `training/`.

### hearts-game
* `Session`: one human seat plus three bots (any seat can be a bot for demos).
* Drives bots step by step so UIs can animate; `bot_step()` returns the next event.
* Undo (to the human's previous decision), hints (an Expert or Hard bot on the human's
  view), trick history, last trick, score sheet (`RoundResult`s), lifetime stats,
  save/load (`GameRecord` JSON plus settings).
* Persistence goes through a small `Storage` trait: files on native, `localStorage` on web.

### hearts-gui
* eframe app with custom-painted table, card sprites from `assets/cards.png`, tweened
  animations (deal, play, trick collection), synthesized sound effects, and panels for
  history, score sheet, stats and settings.
* Bots think on a background thread on native and in a Web Worker running the same wasm
  binary on web (inline, one job per frame, if the worker cannot start).

### hearts-cli
* `bench`: duplicate-format strength evaluation with confidence intervals.
* `selfplay`/`datagen`: training data for `hearts-nn`.
* `explain`, `replay`: inspect decisions and saved games.

## Evaluation methodology

A test bot T plays against three copies of a baseline B. Each deal seed is played four
times with T rotated through every seat, as full games to 100. Report T's points per round
relative to the field (negative is better), win rate (25% is parity), moon rate and time
per move, with 95% confidence intervals over seeds.
