# MDHearts

**MDHearts** is a high-performance, modern implementation of the classic card game **Hearts**, written in **Rust**. 

It features a native Windows (Direct2D) user interface, a browser-playable WebAssembly UI (`web/`), and a sophisticated, multi-tiered Artificial Intelligence system designed for competitive play and research. The project is structured as a 4-crate Cargo workspace, separating core game logic, UI metadata, the native/CLI application, and the WASM bridge.

---

## 🌟 Key Features

*   **Native Windows UI & Web UI:** Uses Direct2D and DirectWrite on Windows, plus a static WebAssembly frontend (`web/`) built via `tools/build-web.sh`.
*   **Advanced AI:** Features multiple bot difficulty levels, ranging from basic heuristics to advanced Monte Carlo-style search algorithms.
*   **High Performance:** Written in 100% Rust, optimizing for zero-allocation game loops during AI simulation.
*   **Determinism:** Fully deterministic game replay support via seed control, essential for AI debugging and regression testing.
*   **Headless Simulation:** Extensive CLI tools for running millions of hands to statistically verify AI improvements.

## 🏗️ Architecture

The project is organized as a Cargo workspace with four crates:

| Crate | Description |
| :--- | :--- |
| **`hearts-core`** | **The Source of Truth.** Pure Rust implementation of Hearts rules, state management, scoring, and card models. Platform-agnostic. |
| **`hearts-ui`** | **UI Metadata & Resources.** Theme palette definitions and logical resource metadata (`resource.rs`, `theme.rs`) with no OS/Direct2D dependencies. |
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
3.  **Hard (FutureHard):** Implements a 1-ply search with "wide" candidate consideration. It simulates the current trick to make optimal decisions based on probability.
4.  **Search (MCTS-like):** A deeper search bot (still experimental) capable of looking ahead multiple tricks.

### AI Configuration

You can control the bot difficulty via environment variables or CLI arguments.

**Environment Variables:**
*   `MDH_BOT_DIFFICULTY`: Sets the bot logic (`easy`, `normal`, `hard`, `search`).
*   `MDH_DEBUG_LOGS`: Set to `1` to see the AI's internal scoring and decision-making process in the console.
*   `MDH_HARD_TIME_CAP_MS`: Limits the thinking time for the Hard/Search bots (default: 50ms).

## 🛠️ CLI Tools & Evaluation

MDHearts is built for research. It includes powerful CLI tools to evaluate bot performance.

### Headless Match
Run a single headless match and see the result:
```bash
cargo run -p hearts-app --bin mdhearts -- --headless --seed 12345
```

### Batch Comparison
Run 1000 games comparing the "Hard" bot (West) against "Normal" bots (others):
```bash
# Usage: <subject_seat> <games> <batch_size>
cargo run -p hearts-app --bin mdhearts --release -- --compare-batch west 1000 50
```

### Explain Decision
Force the AI to explain why it chose a specific card for a specific game state (snapshot):
```bash
cargo run -p hearts-app --bin mdhearts -- --explain-once <path_to_snapshot.json>
```

## 📂 Project Structure

*   `assets/`: Images and resources (card sprites and card backs).
*   `crates/`: Source code for the 4 Rust workspace crates (`hearts-core`, `hearts-ui`, `hearts-app`, `hearts-wasm`).
*   `designs/`: Engineering journals, implementation plans, and AI tuning reports.
*   `docs/`: Detailed documentation on CLI usage, setup, and coding standards.
*   `tools/`: PowerShell and Shell scripts for automated evaluation pipelines and web builds (`tools/build-web.sh`, `tools/run_eval.ps1`).
*   `web/`: Static browser UI (`index.html`, `style.css`, `app.js`, `worker.js`) powered by `hearts-wasm`.

## 📜 License

Private / Proprietary. (See `LICENSE` file if applicable).
