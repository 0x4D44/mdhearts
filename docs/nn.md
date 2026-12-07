# Neural networks for MDHearts

Question from the project owner: should we train our own neural network, small or large, to
play Hearts? This document reports what we built and measured.

**Short answer:** RESULTS_SUMMARY

## 1. What was built

| Piece | Where | Notes |
|---|---|---|
| Feature encoding | `crates/hearts-nn/src/features.rs` | 429 features from a `PlayerView`, all in [0, 1], mostly binary (40–80 non-zeros). Seats relative to the viewer. Versioned (`FEATURE_VERSION`). |
| MLP inference | `crates/hearts-nn/src/net.rs` | ReLU trunk plus three linear heads: play policy (52), pass (52), value (4 relative seats). Plain Rust loops, input-major weights, zero inputs skipped. No BLAS, threads or I/O. Builds for `wasm32-unknown-unknown`. |
| Weight format | `crates/hearts-nn/src/format.rs` | `.hnn`: header, provenance text, layers in f32 or f16, FNV-1a checksum. Rejects feature-version mismatches. The shipped model is embedded with `include_bytes!`. |
| Model API | `crates/hearts-nn/src/lib.rs` | `Model::shipped()`, `policy`, `value`, `values`, `evaluate`, `best_play`, `pass_scores`, `choose_pass`. |
| Teacher bots | `crates/hearts-train/src/{heuristic,pimc}.rs` | A rule-based bot, and PIMC (sample consistent worlds, roll out with the rule bot). Used until the `hearts-ai` search bots land. |
| Data generation | `hearts-train gen` | The actor plays full games and the teacher labels each decision (DAgger when they differ). ~500 bytes per record. |
| Trainer | `hearts-train train` | Hand-written backprop with `ndarray` matmuls (pure-Rust `matrixmultiply`), AdamW, warm-up plus cosine schedule, 2-thread data parallel, deterministic. The gradient is checked against finite differences in a unit test. |
| Evaluation | `hearts-train bench` | Duplicate format: each deal seed is played as 4 full games to 100, with the test bot rotated through every seat. Reports points per round relative to the field (negative is better) and win rate, with 95% CIs over seeds, plus ms/move. |
| Value-leaf search | `hearts-train bench --test value:...` | PIMC whose rollouts are cut after *d* tricks and scored by the value head. |
| RL fine-tuning | `hearts-train rl` | REINFORCE with a learned baseline (the value head) against a league, optionally anchored with imitation rows. |

### Why train in Rust rather than PyTorch

`download.pytorch.org` is blocked here, and the PyPI `torch` wheel for Linux pulls several
GB of CUDA libraries that this CPU-only machine cannot use. The networks are small (≤ 1M
parameters), and a hand-written MLP with batched `matrixmultiply` products trains at about
100k records/s per core, so one epoch over 2M records takes about 20 s on 1–2 cores. Rust
also gives one language end to end. Training, self-play, RL and inference share the same
feature code and forward pass, so there is no export or parity step. The RL loop also needs
the Rust simulator in the inner loop. `training/` therefore holds shell scripts and docs
rather than Python.

## 2. Features

Relative seats: 0 = me, 1 = left (plays after me), 2 = across, 3 = right.

| Block | Size |
|---|---|
| my hand, legal plays, unseen cards | 3 × 52 |
| current-trick cards by relative seat 1..3 | 3 × 52 |
| cards I passed still held by the receiver, plus the receiver's relative seat | 52 + 3 |
| known voids (seats 1..3 × suits) | 12 |
| per seat: points taken / 26, has points, has Q♠ | 12 |
| phase, pass direction, trick position, lead suit, hearts broken, first trick, tricks played | 16 |
| game scores / 128 per seat | 4 |
| suit counts (mine, unseen), unseen penalty, trick penalty, current trick winner | 14 |
| rule flags | 4 |

Datasets store the features quantised to bytes (`x * 255`). The binary features survive
this exactly.

RESULTS_BODY
