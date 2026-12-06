# hearts-gui (`mdhearts`)

The MDHearts front end: one [eframe/egui](https://github.com/emilk/egui) app that runs
natively on Windows, macOS and Linux and in the browser (WebAssembly). Game logic lives in
`hearts-game` (session, undo, hints, history, stats, save/restore) and `hearts-core`.

## Desktop

```bash
cargo run -p hearts-gui --release          # binary: target/release/mdhearts
```

* **Linux** needs the usual windowing and audio headers to build, e.g. on Debian/Ubuntu:
  `sudo apt install libasound2-dev libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev libgl1-mesa-dev`.
  To build without sound (and without ALSA): `cargo build -p hearts-gui --no-default-features`.
* **Windows/macOS** need nothing extra. On Windows the icon is embedded by `build.rs`.
* Settings, statistics and the game in progress are saved as JSON in the per-user data
  directory: `~/.local/share/mdhearts` (Linux),
  `%APPDATA%\0x4D44\mdhearts\data` (Windows),
  `~/Library/Application Support/io.github.0x4D44.mdhearts` (macOS).

## Web

Requires the wasm target and [trunk](https://trunkrs.dev):

```bash
rustup target add wasm32-unknown-unknown      # already listed in rust-toolchain.toml
cargo install trunk --locked                  # once
cd crates/hearts-gui
trunk serve --release                         # http://127.0.0.1:8080, rebuilds on change
trunk build --release --dist dist             # static site in crates/hearts-gui/dist
```

Serve `dist/` from any static web server (it uses relative paths, so a sub-path such as
GitHub Pages works; pass `--public-url /sub/path/` when building for a fixed sub-path).
Trunk downloads a matching `wasm-bindgen` automatically; offline, install it yourself with
`cargo install wasm-bindgen-cli --version <version in Cargo.lock> --locked`.

Without trunk, the equivalent pipeline is:

```bash
cargo build -p hearts-gui --release --target wasm32-unknown-unknown
wasm-bindgen --target web --no-typescript --out-dir dist --out-name mdhearts \
    target/wasm32-unknown-unknown/release/mdhearts.wasm
# then add an index.html that does: import init from "./mdhearts.js"; init();
# plus web/worker.js and a <canvas id="mdhearts_canvas">
```

On the web, progress is stored in `localStorage` (keys starting with `mdhearts.`).

### How bots think without freezing the page

Bot decisions are self-contained `BotJob`s (game record + seat + difficulty + seed). On the
desktop each job runs on a background thread. On the web, `web/worker.js` starts a module
Web Worker that loads the same wasm binary; `main` detects that it has no `window` and
serves jobs posted by the page. If the worker cannot start, jobs run on the main thread,
one per frame. Results are tagged with the position they were computed for, so results
that arrive after an undo or a new game are ignored.

## Controls

Mouse: click a card to play it (or to select it for passing), then press **Pass**.
Keyboard: `←`/`→` choose a card, `Enter`/`Space` play or select, `P` pass, `H` hint,
`Ctrl+Z`/`U` undo, `F2` new game, `Enter` continue after a round, `Esc` close a panel.

## Code map

| File | Purpose |
|------|---------|
| `app.rs` | App state; `logic()` runs commands, bot results, animations, saving |
| `table.rs`, `layout.rs`, `draw.rs` | Table painting, geometry and sprite drawing |
| `anim.rs` | Animation timeline and the table scene it drives |
| `panels.rs`, `overlays.rs` | History, scores, stats, settings, help; dialogs, moon celebration |
| `thinker.rs` | Bot jobs on threads (native) or a Web Worker (web) |
| `sound/` | Runtime-synthesized effects; cpal (native) and Web Audio (web) output |
| `platform.rs` | File / `localStorage` persistence, seeds |
| `assets.rs` | Card atlas, backs, icon (embedded) |
