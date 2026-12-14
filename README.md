# MDHearts

**MDHearts** is a high-performance, modern implementation of the classic card game **Hearts**, written in **Rust**. 

It features a native Windows (Direct2D) user interface, a browser-playable WebAssembly UI (`web/`), and a sophisticated, multi-tiered Artificial Intelligence system designed for competitive play and research. The project is structured as a 3-crate Cargo workspace, separating core game logic, the native/CLI application, and the WASM bridge.

---

## 🌟 Key Features

*   **Native Windows UI & Web UI:** Uses Direct2D and DirectWrite on Windows, plus a static WebAssembly frontend (`web/`) built via `tools/build-web.sh`.
*   **Advanced AI:** Features multiple bot difficulty levels, ranging from basic heuristics to advanced Monte Carlo-style search algorithms.
*   **High Performance:** Written in 100% Rust, optimizing for zero-allocation game loops during AI simulation.
*   **Determinism:** Fully deterministic game replay support via seed control, essential for AI debugging and regression testing.
*   **Headless Simulation:** Extensive CLI tools for running millions of hands to statistically verify AI improvements.

## 🏗️ Architecture

The project is organized as a Cargo workspace with three crates:

| Crate | Description |
| :--- | :--- |
| **`hearts-core`** | **The Source of Truth.** Pure Rust implementation of Hearts rules, state management, scoring, and card models. Platform-agnostic. |
| **`hearts-app`** | **Application Layer.** Entry point, Win32/Direct2D UI (`platform/`), `GameController`, AI planners (`bot/`), and CLI evaluation tooling. |
| **`hearts-wasm`** | **WebAssembly Bridge.** `wasm-bindgen` bindings exposing `HeartsEngine` to the browser UI in `web/`. |

## 🚀 Getting Started

### Prerequisites
*   **OS:** Windows 10 or 11 (Required for the GUI).
*   **Build Tool:** Rust (latest stable).

### Building and Running

1.  **Clone the repository:**
    ```bash
    git clone https://github.com/0x4D44/mdhearts.git
    cd mdhearts
    ```

2.  **Run the Game (Windows GUI):**
    This compiles the project and launches the native Windows application.
    ```bash
    cargo run -p hearts-app --bin mdhearts --release
    ```

3.  **Build the WebAssembly Frontend:**
    Requires `rustup target add wasm32-unknown-unknown` and `wasm-bindgen-cli` matching `Cargo.lock`.
    ```bash
    bash tools/build-web.sh
    ```

4.  **Run Tests:**
    Run the comprehensive test suite (including the rigorous AI logic tests).
    ```bash
    cargo test --all
    ```

## 🤖 The AI System

MDHearts includes several distinct AI "Planners":

1.  **Easy / Legacy:** Basic rule-following. Avoids penalties but lacks strategic depth.
2.  **Normal (Heuristic):** A strong heuristic-based bot. It understands "Shooting the Moon", defensive passing, and suit voiding.
3.  **Hard (`FutureHard`):** Bitmask PIMC (Perfect Information Monte Carlo) search with exact endgame solver (default 40ms think cap).
4.  **Search (`SearchLookahead`):** Deeper bitmask PIMC search with higher determinization/rollout budget and exact endgame solver (default 150ms think cap).

### AI Configuration

You can control the bot difficulty via environment variables or CLI arguments.

**Environment Variables:**
*   `MDH_BOT_DIFFICULTY`: Sets the bot logic (`easy`, `normal`, `hard`, `search`).
*   `MDH_DEBUG_LOGS`: Set to `1` to see the AI's internal scoring and decision-making process in the console.
*   `MDH_HARD_TIME_CAP_MS`: Overrides the wall-clock think cap for Hard/Search bots (defaults: 40ms for Hard, 150ms for Search).

## 🛠️ CLI Tools & Evaluation

MDHearts is built for research. It includes powerful CLI tools to evaluate bot performance.

### Headless Match
Run a headless head-to-head round (Normal vs Hard) starting at seed 12345:
```bash
cargo run -p hearts-app --bin mdhearts -- --match-batch west 12345 1 normal hard
```

### Batch Comparison
Compare Normal vs Hard decisions for West across 50 seeds starting at seed 1000:
```bash
# Usage: <seat> <seed_start> <count> [diffA diffB] [--out <path>] [--only-disagree]
cargo run -p hearts-app --bin mdhearts --release -- --compare-batch west 1000 50
```

### Explain Decision
Explain why the AI chose a specific card from a saved snapshot (or from a seed):
```bash
cargo run -p hearts-app --bin mdhearts -- --explain-snapshot <path_to_snapshot.json> west
cargo run -p hearts-app --bin mdhearts -- --explain-once 100 west hard
```

## 📂 Project Structure

*   `assets/`: Images and resources (card sprites and card backs).
*   `crates/`: Source code for the 3 Rust workspace crates (`hearts-core`, `hearts-app`, `hearts-wasm`).
*   `designs/`: Engineering journals, implementation plans, and AI tuning reports.
*   `docs/`: Detailed documentation on CLI usage, setup, and coding standards.
*   `tools/`: PowerShell and Shell scripts for automated evaluation pipelines and web builds (`tools/build-web.sh`, `tools/run_eval.ps1`).
*   `web/`: Static browser UI (`index.html`, `style.css`, `app.js`, `worker.js`) powered by `hearts-wasm`.

## 📜 License

Private / Proprietary. (See `LICENSE` file if applicable).
