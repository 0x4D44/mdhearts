# MDHearts Architecture Summary

**Date:** 2025-11.06
**Purpose:** High-level architecture overview synthesizing all component documentation

---

## Executive Summary

MDHearts is a production-quality Rust implementation of Microsoft Hearts featuring sophisticated multi-difficulty AI, a native Win32/Direct2D UI, a WebAssembly browser UI (`web/`), and comprehensive CLI evaluation tools. The architecture separates concerns across 3 Cargo crates (`hearts-core`, `hearts-app`, `hearts-wasm`).

**Key Metrics:**
- 3 workspace crates (`hearts-core`, `hearts-app`, `hearts-wasm`) plus static browser UI (`web/`)
- 4 AI difficulty levels (Easy, Normal, Hard, Search) with bitmask PIMC search & exact endgame solver
- 40ms Hard / 150ms Search default think caps, 60 FPS native rendering
- Extensive unit/integration tests and evaluation scripts

---

## System Architecture

### Three-Tier Design

**Tier 1: hearts-core (Game Engine)**
- Pure Rust, platform-independent
- Deterministic Hearts rules implementation
- ~2,500 lines, zero unsafe code
- Key types: Card, Hand, Trick, RoundState, ScoreBoard
- Snapshot serialization for testing

**Tier 2: hearts-app (Platform + AI + CLI)**
- Win32/Direct2D native UI (`platform/` module)
- Sophisticated AI system (`bot/` module: heuristic, bitmask PIMC search, exact endgame solver)
- Comprehensive CLI tools for evaluation
- `GameController` orchestrating all layers
- Telemetry and dataset export

**Tier 3: hearts-wasm & `web/` (WebAssembly Browser UI)**
- `wasm-bindgen` wrapper (`HeartsEngine`) over `hearts-core` + `hearts-app`
- Static browser frontend in `web/` (`index.html`, `style.css`, `app.js`, `worker.js`) running AI off the main thread in a Web Worker
- Packaged into a self-contained static site by `tools/build-web.sh`

### Dependency Graph

```
hearts-wasm (WebAssembly bridge for web/)
├── hearts-core (game rules)
├── hearts-app (controller + AI planners)
├── wasm-bindgen
└── serde / serde_json

hearts-app
├── hearts-core (game rules)
├── windows 0.62 (Win32/D2D APIs, #[cfg(windows)])
├── parking_lot (fast mutexes)
└── serde ecosystem

hearts-core
├── rand
└── serde
```

Clean separation: no circular dependencies, core is fully portable.

---

## AI System Architecture

### Four Difficulty Levels

**1. Easy (Legacy)**
- Simple heuristics
- <1μs per decision
- Beginner level

**2. Normal (Heuristic) - Default**
- Feature-based scoring with ~15 weighted factors
- Single-trick simulation
- 5-50μs per decision
- Intermediate level
- 9 tunable weights via environment variables

**3. Hard (PIMC Search) - Advanced**
- Whole-trick bitmask PIMC (Perfect Information Monte Carlo) search over belief-consistent opponent worlds (`UnseenTracker::sample_world`)
- Common Random Numbers across root legal moves, with deterministic RNG seeded strictly from public state + own hand
- Exact bitmask double-dummy endgame solver for positions with ≤5 cards remaining
- 40ms default wall-clock think cap (deterministic step-budget mode for regression testing)
- Configurable fallback to `PlayPlannerHard` heuristic continuation search if deep search is disabled

**4. Search (Deep PIMC + Endgame) - Expert**
- Higher-budget whole-trick bitmask PIMC search with deeper lookahead and wider world sampling
- Exact bitmask double-dummy endgame solver for positions with ≤5 cards remaining unconditionally, plus gated 6-card positions (when remaining penalties ≤8 or a Shoot-the-Moon is still possible)
- Thread-local 65,536-entry Zobrist transposition table (~1 MB, O(1) generation clear, WASM-safe)
- Exact card-equivalence pruning and moon-shooting terminal evaluation
- 150ms default wall-clock think cap with strict deadline and cancellation checks

### AI Decision Flow

**Normal AI:**
1. Generate legal cards
2. Score each with weighted features
3. Simulate trick outcome
4. Select highest score

**Hard & Search AI (Bitmask PIMC + Exact Endgame):**
1. Check if endgame (≤5 cards for Hard; ≤5 cards unconditionally + gated 6-card positions for Search)
   - If yes: Run `EndgameSolver` (exact bitmask double-dummy solver over belief-consistent worlds) with clean timeout fallback
   - If no: Continue to whole-trick bitmask PIMC search (`search_deep.rs`)
2. Sample K belief-consistent opponent hands via `UnseenTracker::sample_world` (never peeks at hidden opponent cards; Common Random Numbers across all root moves)
3. Evaluate each legal root move across the sampled worlds using whole-trick bitmask rollouts, sharp opponent policy, and centipoint leaf evaluation (with subtle `PlayPlanner` tie-breaking)
4. Respect the default think cap (40ms Hard / 150ms Search) or deterministic step budget, returning the highest-scoring legal move (or heuristic fallback on timeout)

**Endgame Solver (Exact Bitmask Double-Dummy):**
1. Encode hands, trick, hearts-broken state, and penalties into compact 52-bit `[u64; 4]` bitmasks
2. Solve each sampled world with Max^n / alpha-beta search, card-equivalence pruning, zero-remaining-penalties cutoffs, and Shoot-the-Moon terminal scoring
3. Memoize positions in the reusable 65,536-entry thread-local Zobrist TT (~1 MB)
4. Average exact utilities across sampled worlds; return `None` cleanly if deadline or cancellation triggers

### Bot Components

- **mod.rs:** Core types (`BotContext`, `BotDifficulty`, `BotStyle`, `DecisionLimit`)
- **play.rs:** `PlayPlanner` (Normal heuristic AI)
- **search.rs:** `PlayPlannerHard` (Hard planner entrypoint, heuristic continuation search fallback, and deterministic evaluation)
- **search_deep.rs:** `DeepSearchEngine` (whole-trick bitmask PIMC search engine for Hard and Search)
- **endgame.rs:** `EndgameSolver` (compact 52-bit bitmask representation and exact double-dummy endgame solver)
- **pass.rs:** `PassPlanner` (card passing logic)
- **tracker.rs:** `UnseenTracker` (void inference, beliefs, and belief-consistent world sampling)
- **adviser.rs:** Optional external bias system

---

## Platform Integration

### Win32/Direct2D Stack

**Window Management:**
- RegisterClassW + CreateWindowExW
- Standard Win32 message loop
- Per-monitor V2 DPI awareness

**Rendering:**
- Hardware-accelerated Direct2D
- Device loss recovery
- 60 FPS with animations
- Card atlas (1248×384, 96×96 per card)
- 10 card back variants

**Animations:**
- Play: 260ms ease-out
- Collect: 350ms + 320ms two-phase
- Pass: Three-phase simultaneous

**Safety:**
- 211 unsafe blocks (all FFI)
- Documented invariants for each
- Isolated in platform/ module

---

## CLI Evaluation System

### Command Categories

**1. Snapshot Management**
- `--export-snapshot`: Save game state to JSON
- `--import-snapshot`: Load and inspect state

**2. AI Explanation**
- `--explain-once <seed> <seat>`: Single decision analysis
- `--explain-batch <seat> <start> <count>`: Multi-seed analysis
- `--explain-json`: Detailed JSON with candidate breakdown

**3. AI Comparison**
- `--compare-once`: Normal vs Hard single decision
- `--compare-batch`: CSV comparison across seeds
- `--only-disagree`: Filter to disagreements only

**4. Head-to-Head Evaluation**
- `--match-batch`: Simulate games A vs B, output penalty CSVs
- `--match-mixed-file`: Mixed-seat tournaments (NNHH, HHNN, etc.)

**5. Utility**
- `--show-weights`: Display active AI weights
- `--show-hard-telemetry`: Export decision data to NDJSON

### Evaluation Scripts (14 total)

**Bash/PowerShell:**
- `run_eval.sh` / `run_eval.ps1`: Full deterministic evaluation
- `smoke_fast.sh`: Ultra-fast CI smoke (2 seeds per seat, `SMOKE_COUNT=2`)
- `compare_small.sh` / `compare_medium.sh`: Quick comparisons
- `check_smoke_artifacts.sh`: Validate CSV outputs
- `index_compare.sh`: Generate markdown indexes

### Deterministic Evaluation

```bash
MDH_HARD_DETERMINISTIC=1
MDH_HARD_TEST_STEPS=120
mdhearts --compare-batch west 1000 50 --out results.csv
```

Critical for reproducible AI research and regression testing.

---

## Controller Orchestration

### Responsibilities

1. **Game State Management**
   - Owns MatchState, ScoreBoard, UnseenTracker
   - Enforces game rules via hearts-core
   - Validates all state transitions

2. **Bot Integration**
   - Spawns worker threads for bot thinking
   - Enforces timeout with fallback strategies
   - Provides immutable BotContext snapshot

3. **State Coordination**
   - Match → Round → Trick → Play flow
   - Passing phase → Playing phase transitions
   - Round scoring with shoot-the-moon detection

4. **Telemetry Collection**
   - Records Hard AI decision data
   - Exports to NDJSON for analysis
   - Manages telemetry retention (default 20 exports)

### Threading Model

```
Main Thread (UI)              Worker Thread (Bot)
      │                              │
      ├─ Start bot thinking ────────►│
      │                              │ Compute decision
      │                              │ (with timeout)
      │◄─── Return card ─────────────┤
      ├─ Validate & apply
      └─ Update UI
```

---

## Build System & CI

### Workspace Structure

```
Cargo.toml (workspace root)
.cargo/config.toml (-D warnings)
├── crates/hearts-core/
├── crates/hearts-app/
│   ├── src/
│   ├── benches/ (2 Criterion suites)
│   └── build.rs (timestamp, Windows resources)
├── crates/hearts-wasm/
└── web/ (index.html, style.css, app.js, worker.js)
```

### CI Pipeline (GitHub Actions)

**Job 1: test (Linux + Windows matrix)**
- Format check (`cargo fmt --all -- --check`)
- Lint (`cargo clippy --workspace --all-targets -- -D warnings`)
- Build (`cargo build --all --release`)
- WASM check & build on Linux (`cargo clippy --target wasm32-unknown-unknown -p hearts-wasm -- -D warnings` and `cargo build --target wasm32-unknown-unknown --release -p hearts-wasm`)
- Test (`cargo test --all --verbose`)
- Cached cargo registry

**Job 2: eval-smoke (Linux, PR only)**
- Deterministic Hard AI (60 steps)
- 5 seeds per seat
- Compare & match evaluation

**Job 3: ultra-smoke (Linux, PR only)**
- 2 seeds per seat, 2 configs (NNHH + HHNN)
- Artifact validation
- Upload CSVs

### Quality Gates

- ✅ Zero warnings (`-D warnings` enforced)
- ✅ Clippy passes
- ✅ All tests pass
- ✅ Smoke tests succeed (PR only)
- ✅ Format check (cargo fmt)

---

## Key Design Decisions

### 1. Cargo Workspace (3 Crates)
**Rationale:** Clean separation without over-fragmentation. `hearts-core` is portable game rules, `hearts-app` holds the AI/controller/CLI and native Win32/D2D UI, and `hearts-wasm` exposes `HeartsEngine` to the browser UI in `web/`.

### 2. Win32/Direct2D (Not WinUI 3)
**Rationale:** Maximum control, best performance, no framework overhead. Acceptable trade-off: Windows-only.

### 3. Unified Bitmask PIMC Search & Exact Endgame Solver
**Rationale:** Zero-allocation 52-bit bitmask game states + belief-consistent world sampling + a compact ~1 MB Zobrist TT deliver strong tactical play and exact endgames within tight 40ms Hard / 150ms Search caps, stay 100% fair (no peeking), run smoothly in WebAssembly, and remain deterministic under step-budget mode.

### 4. Deterministic Mode
**Rationale:** Critical for reproducible testing, fair benchmarking, AI research. Step-based budget instead of wall-clock time.

### 5. Extensive CLI Tooling
**Rationale:** AI research requires batch evaluation, automated testing, external analysis. 20+ commands enable rigorous development.

---

## Data Flow

### Player Turn
```
Human Click
  → Platform (WM_LBUTTONDOWN, pixel to card)
  → Controller (validate against legal moves)
  → RoundState (play_card, update state)
  → Check trick complete (4 cards)
  → Determine winner (highest of led suit)
  → Award penalties, update UnseenTracker
  → Check round end (no cards left)
  → Score round (shoot moon detection)
  → Update ScoreBoard
  → Check match end (player ≥ 100)
  → UI refresh
```

### Bot Turn
```
Controller spawns worker thread
  → Bot receives immutable BotContext
  → Bot computes decision (Normal or Hard AI)
  → Worker returns card (with timeout)
  → Controller validates card is legal
  → Apply to RoundState
  → Continue game flow
```

---

## Quality Attributes Achieved

**Performance:**
- ✅ Normal AI: 5-50μs (target: <100μs)
- ✅ Hard / Search AI: 40ms Hard / 150ms Search default caps (deterministic step-budget mode for CI)
- ✅ Rendering: 60 FPS (target: 60 FPS)
- ✅ Startup: <1s cold start

**Testability:**
- ✅ 74 test files
- ✅ Deterministic gameplay
- ✅ Snapshot-based regression tests
- ✅ CLI evaluation framework

**Maintainability:**
- ✅ Clean layer separation
- ✅ Zero warnings enforced
- ✅ 162 design documents
- ✅ Comprehensive code docs

**Tunability:**
- ✅ 60+ configuration parameters
- ✅ CLI flags for overrides
- ✅ External adviser bias
- ✅ Feature flags for staging work


## Reliability Enhancements (2025-11-18)

- **Rules Fidelity:** `RoundState::validate_play`/`legal_cards` centralize legality checks so bots/UI share the same logic without cloning entire rounds.
- **Tracker Integrity:** Passing no longer reveals cards; `UnseenTracker` rebuilds after passes so the unseen set always reflects 52 minus played cards.
- **Telemetry Retention:** `TelemetrySink::push` now enforces retention caps immediately, turning the sink into a ring buffer for long GUI sessions.
- **Regression Coverage:** Stage 1 guard tests (`hard_guard_round_leader_saturated_blocks_feed`, `hard_flat_scores_uses_round_leader_penalties_gt0`) run in CI via deterministic fixtures guarded by feature flags and mutexes.

---

## Component Documentation

Detailed architecture documentation for each component:

1. **hearts-core crate:** `wrk_docs/2025.11.06 - Architecture - hearts-core crate.md`
   - Complete model breakdown (Card, Hand, Trick, Round, Score, etc.)
   - Game rules implementation
   - Serialization system

2. **hearts-wasm crate & `web/`:** `crates/hearts-wasm/` + `web/`
   - `wasm-bindgen` bindings (`HeartsEngine`) for browser play and AI inspection
   - Web Worker RPC bridge (`web/worker.js`) and static browser UI (`web/app.js`, `web/style.css`, `web/index.html`)

3. **AI Bot System:** `wrk_docs/2025.11.06 - Architecture - AI Bot System.md`
   - All 6 modules detailed
   - Normal vs Hard AI algorithms
   - 60+ configuration parameters
   - Belief system and void inference
   - Performance characteristics

4. **Platform Layer:** `wrk_docs/2025.11.06 - Architecture - Platform Layer.md`
   - Win32 window management
   - Direct2D rendering pipeline
   - Animation system (3 types)
   - Asset loading (WIC-based)
   - Safety considerations (211 unsafe blocks)

5. **Controller & Orchestration:** `wrk_docs/2025.11.06 - Architecture - Controller and Orchestration.md`
   - Game flow state machines
   - Bot integration patterns
   - Threading model
   - Telemetry collection

6. **CLI & Evaluation:** `wrk_docs/2025.11.06 - Architecture - CLI and Evaluation System.md`
   - 20+ CLI commands
   - Output formats (console, CSV, JSON, NDJSON)
   - Deterministic evaluation support

7. **Build & Tooling:** `wrk_docs/2025.11.06 - Architecture - Build System and Tooling.md`
   - Workspace structure and dependencies
   - CI pipeline (3 jobs)
   - 14 evaluation scripts
   - Quality gates
   - Testing infrastructure (74 files, 2 benchmarks)

---

## Conclusion

MDHearts demonstrates a **production-quality architecture** for a sophisticated card game implementation:

- ✅ Clean 3-tier architecture with no circular dependencies
- ✅ Sophisticated AI with 4 difficulty levels and 60+ tunable parameters
- ✅ Native platform integration with hardware-accelerated rendering
- ✅ Comprehensive evaluation tooling for AI research
- ✅ Deterministic gameplay enabling reproducible testing
- ✅ Type-safe Rust with zero warnings policy
- ✅ Extensive documentation (162 design docs + comprehensive architecture analysis)

**Architectural Highlights:**
- Immutability and snapshot isolation for thread safety
- Shallow search proving sufficient for strong play
- Leverage-based adaptive search depth
- Belief-guided opponent modeling
- Extensive telemetry for AI research
- Rich CLI tooling ecosystem

**Recommended For:**
- Card game AI implementations
- Game AI research and education
- Real-time AI systems requiring explainability
- Native Windows game development
- Rust game development patterns

This architecture proves that **well-engineered heuristics + shallow search + opponent modeling** can produce expert-level play without deep search or machine learning, while maintaining real-time performance and full explainability.



